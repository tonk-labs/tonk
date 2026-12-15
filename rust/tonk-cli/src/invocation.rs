//! The invocation a command runs for: its standard streams, working
//! directory and environment.
//!
//! A command run by `tonk` itself uses the process's own. A command the
//! daemon runs for a client uses the client's: the client passes its stdin,
//! stdout and stderr over the socket, with its working directory and
//! environment, and the daemon runs the command inside [`Invocation::scope`].
//! Several commands run in one daemon at once, each in its own scope, so
//! everything a command reads from "the process" goes through here instead:
//! [`print!`](crate::print)-family macros, [`stdout`], [`stdin`], [`var`],
//! [`current_dir`] and [`absolute`].
//!
//! A task the command spawns does not inherit the scope; it sees the
//! daemon's own process, whose streams are `/dev/null`.

use std::{
    collections::HashMap,
    ffi::{OsStr, OsString},
    fs::File,
    io::{self, IsTerminal, Read, Write},
    os::fd::FromRawFd as _,
    path::{Path, PathBuf},
    sync::Arc,
};

/// One client's streams, working directory and environment.
#[derive(Debug)]
pub struct Invocation {
    /// The client's working directory.
    pub cwd: PathBuf,
    /// The client's whole environment.
    pub env: HashMap<OsString, OsString>,
    /// The client's stdin.
    pub stdin: File,
    /// The client's stdout, kept to ask whether it is a terminal.
    stdout: File,
    /// The client's stderr, kept to ask whether it is a terminal.
    stderr: File,
    /// Output on its way to the client, in the order it was written.
    writes: std::sync::Mutex<Option<Writes>>,
    writer: std::sync::Mutex<Option<std::thread::JoinHandle<()>>>,
    /// The descriptors this invocation owns on the client's streams (the
    /// writer thread's copies close when it ends).
    descriptors: Vec<std::os::fd::RawFd>,
    /// The client went away: the command stops at its next await, and any
    /// wait for a lock gives up.
    cancelled: std::sync::atomic::AtomicBool,
    cancelling: tokio::sync::Notify,
    /// The way back to the client, to have it open a browser.
    browser: Option<Browser>,
}

/// A client's side channel for opening a browser in its own environment:
/// the connection (written to directly) and the client's answers, which
/// the daemon's reader of that connection passes on.
#[derive(Debug)]
pub struct Browser {
    /// The connection to the client, for writing.
    pub connection: std::os::unix::net::UnixStream,
    /// Whether the client opened each URL asked of it.
    pub answers: std::sync::Mutex<std::sync::mpsc::Receiver<bool>>,
}

/// How long a command waits for its client to open a browser.
const BROWSER_WAIT: std::time::Duration = std::time::Duration::from_secs(30);

/// Open `url` in a browser where the user is: from this process when the
/// command runs here, from the client's process (its display, its session,
/// its `BROWSER`) when the daemon runs it. Returns whether it opened.
pub fn open_browser(url: &str) -> bool {
    let current = CURRENT.try_with(Arc::clone).ok();
    let Some(browser) = current
        .as_deref()
        .and_then(|current| current.browser.as_ref())
    else {
        return webbrowser::open(url).is_ok();
    };
    let line = format!("open {url}\n");
    if write_fully(&browser.connection, line.as_bytes()).is_err() {
        return false;
    }
    browser
        .answers
        .lock()
        .expect("browser answers")
        .recv_timeout(BROWSER_WAIT)
        .unwrap_or(false)
}

/// Write all of `bytes` to a socket that may be non-blocking.
fn write_fully(mut socket: &std::os::unix::net::UnixStream, mut bytes: &[u8]) -> io::Result<()> {
    while !bytes.is_empty() {
        match socket.write(bytes) {
            Ok(0) => return Err(io::Error::from(io::ErrorKind::WriteZero)),
            Ok(n) => bytes = &bytes[n..],
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

/// [`tokio::spawn`], keeping the spawning command's invocation: what the
/// task prints reaches the command's client while the command runs, and
/// the daemon's log after it.
pub fn spawn<F>(future: F) -> tokio::task::JoinHandle<F::Output>
where
    F: std::future::Future + Send + 'static,
    F::Output: Send + 'static,
{
    match CURRENT.try_with(Arc::clone) {
        Ok(current) => tokio::spawn(CURRENT.scope(current, future)),
        Err(_) => tokio::spawn(future),
    }
}

/// A command run for a client asked to end the process (a test hook that
/// stands in for a crash): only the command ends, with this exit code.
#[derive(Debug)]
pub struct Exit(pub i32);

/// End the command with `code`: the process, when it runs here; only the
/// command, when the daemon runs it for a client.
pub fn exit(code: i32) -> ! {
    if is_remote() {
        std::panic::panic_any(Exit(code));
    }
    std::process::exit(code)
}

/// Whether the client this command runs for went away.
pub fn is_cancelled() -> bool {
    with(|current| current.cancelled.load(std::sync::atomic::Ordering::SeqCst)).unwrap_or(false)
}

/// Lock `file`, waiting as long as another holds it. A command the daemon
/// runs stops waiting once its client has gone, with
/// [`io::ErrorKind::Interrupted`].
pub fn lock(file: &File, exclusive: bool) -> io::Result<()> {
    if !is_remote() {
        return if exclusive {
            file.lock()
        } else {
            file.lock_shared()
        };
    }
    loop {
        let tried = if exclusive {
            file.try_lock()
        } else {
            file.try_lock_shared()
        };
        match tried {
            Ok(()) => return Ok(()),
            Err(std::fs::TryLockError::WouldBlock) if is_cancelled() => {
                return Err(io::Error::new(
                    io::ErrorKind::Interrupted,
                    "the command's client went away",
                ));
            }
            Err(std::fs::TryLockError::WouldBlock) => {
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
            Err(std::fs::TryLockError::Error(error)) => return Err(error),
        }
    }
}

/// Output on its way to the writer thread: whether it is for stderr, and
/// the bytes.
type Writes = std::sync::mpsc::Sender<(bool, Vec<u8>)>;

tokio::task_local! {
    static CURRENT: Arc<Invocation>;
}

impl Invocation {
    /// An invocation over a client's streams, working directory and
    /// environment.
    ///
    /// Output is written by a thread of its own, so a client that reads
    /// slowly holds up only its own command's writes, never the daemon.
    pub fn new(
        cwd: PathBuf,
        env: HashMap<OsString, OsString>,
        stdin: File,
        stdout: File,
        stderr: File,
    ) -> io::Result<Self> {
        use std::os::fd::AsRawFd as _;
        let (send, receive) = std::sync::mpsc::channel::<(bool, Vec<u8>)>();
        let mut out = stdout.try_clone()?;
        let mut err = stderr.try_clone()?;
        // Only descriptors this invocation owns for its whole life: the
        // writer thread closes its own copies when it ends, and a number
        // freed that way may already name another client's socket.
        let descriptors = vec![stdin.as_raw_fd(), stdout.as_raw_fd(), stderr.as_raw_fd()];
        let writer = std::thread::Builder::new()
            .name("tonk-output".into())
            .spawn(move || {
                // A reader that went away fails every later write; the
                // command finishes regardless.
                let (mut out_ok, mut err_ok) = (true, true);
                for (to_err, bytes) in receive {
                    if to_err && err_ok {
                        err_ok = err.write_all(&bytes).is_ok();
                    } else if !to_err && out_ok {
                        out_ok = out.write_all(&bytes).is_ok();
                    }
                }
            })?;
        Ok(Self {
            cwd,
            env,
            stdin,
            stdout,
            stderr,
            writes: std::sync::Mutex::new(Some(send)),
            writer: std::sync::Mutex::new(Some(writer)),
            descriptors,
            cancelled: std::sync::atomic::AtomicBool::new(false),
            cancelling: tokio::sync::Notify::new(),
            browser: None,
        })
    }

    /// Have browsers opened by the client, through `browser`.
    pub fn with_browser(mut self, browser: Browser) -> Self {
        self.browser = Some(browser);
        self
    }

    /// Point every descriptor this invocation holds on the client's
    /// streams at `/dev/null`, so nothing keeps the client's terminal or
    /// pipes open: once the command is over, or its client gone.
    fn release(&self) {
        if let Ok(null) = File::options().read(true).write(true).open("/dev/null") {
            use std::os::fd::AsFd as _;
            for fd in &self.descriptors {
                // SAFETY: each descriptor is one this invocation owns and
                // keeps open until it is dropped; dup2 over it swaps what
                // it refers to without invalidating it.
                let mut target = unsafe { std::os::fd::OwnedFd::from_raw_fd(*fd) };
                let _ = rustix::io::dup2(null.as_fd(), &mut target);
                std::mem::forget(target);
            }
        }
    }

    /// The client went away: let go of its streams at once — whatever the
    /// command is doing, nothing holds the client's terminal or pipes open
    /// any longer — and stop the command at its next await.
    pub fn cancel(&self) {
        self.cancelled
            .store(true, std::sync::atomic::Ordering::SeqCst);
        drop(self.writes.lock().expect("output lock").take());
        self.release();
        self.cancelling.notify_one();
    }

    /// An invocation with no client: work a command left behind, run with
    /// that command's working directory and environment, its output
    /// discarded.
    pub fn detached(cwd: PathBuf, env: HashMap<OsString, OsString>) -> io::Result<Self> {
        let null = || File::options().read(true).write(true).open("/dev/null");
        Self::new(cwd, env, null()?, null()?, null()?)
    }

    /// Run `future` as this invocation, then wait until everything it
    /// wrote has reached the client's streams.
    pub async fn scope<F: std::future::Future>(self, future: F) -> F::Output {
        let current = Arc::new(self);
        let output = CURRENT.scope(current.clone(), future).await;
        current.finish().await;
        output
    }

    /// As [`Self::scope`], but `None` once [`Self::cancel`] was called: the
    /// future is dropped at its next await.
    pub async fn scope_cancellable<F: std::future::Future>(
        self: Arc<Self>,
        future: F,
    ) -> Option<F::Output> {
        let output = CURRENT
            .scope(self.clone(), async {
                tokio::select! {
                    biased;
                    () = self.cancelling.notified() => None,
                    output = future => Some(output),
                }
            })
            .await;
        self.finish().await;
        output
    }

    async fn finish(&self) {
        drop(self.writes.lock().expect("output lock").take());
        let writer = self.writer.lock().expect("output lock").take();
        if let Some(writer) = writer {
            let _ = tokio::task::spawn_blocking(move || writer.join()).await;
        }
        // A task the command spawned may still hold this invocation; what it
        // writes from now on goes to the daemon's own streams (its log).
        self.release();
    }

    fn send(&self, to_err: bool, bytes: &[u8]) -> io::Result<()> {
        match self.writes.lock().expect("output lock").as_ref() {
            Some(send) => send
                .send((to_err, bytes.to_vec()))
                .map_err(|_| io::Error::from(io::ErrorKind::BrokenPipe)),
            None => Err(io::Error::from(io::ErrorKind::BrokenPipe)),
        }
    }
}

fn with<R>(f: impl FnOnce(&Invocation) -> R) -> Option<R> {
    CURRENT.try_with(|current| f(current)).ok()
}

/// The working directory and environment of the command running now, for
/// work it leaves to run after it ([`Invocation::detached`]).
pub fn environment() -> Option<(PathBuf, HashMap<OsString, OsString>)> {
    with(|current| (current.cwd.clone(), current.env.clone()))
}

/// Whether this command runs for a client of the daemon.
pub fn is_remote() -> bool {
    with(|_| ()).is_some()
}

/// An environment variable, as the invoking process saw it.
pub fn var_os(name: impl AsRef<OsStr>) -> Option<OsString> {
    let name = name.as_ref();
    with(|current| current.env.get(name).cloned()).unwrap_or_else(|| std::env::var_os(name))
}

/// An environment variable as UTF-8, as [`std::env::var`] reads it.
pub fn var(name: impl AsRef<OsStr>) -> Result<String, std::env::VarError> {
    match var_os(name) {
        Some(value) => value.into_string().map_err(std::env::VarError::NotUnicode),
        None => Err(std::env::VarError::NotPresent),
    }
}

/// The invoking process's working directory.
pub fn current_dir() -> io::Result<PathBuf> {
    with(|current| current.cwd.clone()).map_or_else(std::env::current_dir, Ok)
}

/// `path` resolved against the invoking process's working directory, so a
/// relative path a client typed names the file it meant.
pub fn absolute(path: impl AsRef<Path>) -> PathBuf {
    let path = path.as_ref();
    if path.is_absolute() {
        return path.to_owned();
    }
    match with(|current| current.cwd.join(path)) {
        Some(joined) => joined,
        None => path.to_owned(),
    }
}

/// A handle on one of the invocation's output streams.
pub struct Output {
    remote: Option<Arc<Invocation>>,
    stderr: bool,
}

impl Output {
    fn file(&self) -> Option<&File> {
        self.remote.as_deref().map(|current| {
            if self.stderr {
                &current.stderr
            } else {
                &current.stdout
            }
        })
    }
}

impl Output {
    /// Whether the stream is a terminal.
    pub fn is_terminal(&self) -> bool {
        match self.file() {
            Some(file) => file.is_terminal(),
            None if self.stderr => io::stderr().is_terminal(),
            None => io::stdout().is_terminal(),
        }
    }
}

impl Write for Output {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.write_all(buf).map(|()| buf.len())
    }

    fn write_all(&mut self, buf: &[u8]) -> io::Result<()> {
        match self.remote.as_deref() {
            Some(current) if current.send(self.stderr, buf).is_ok() => Ok(()),
            // The command is over (a task it spawned outlived it): the
            // process's own streams, which in the daemon are its log.
            _ if self.stderr => io::stderr().write_all(buf),
            _ => io::stdout().write_all(buf),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match self.remote.as_deref() {
            Some(_) => Ok(()),
            None if self.stderr => io::stderr().flush(),
            None => io::stdout().flush(),
        }
    }
}

/// Writes to the invocation's stdout from async code.
impl tokio::io::AsyncWrite for Output {
    fn poll_write(
        self: std::pin::Pin<&mut Self>,
        _: &mut std::task::Context<'_>,
        buf: &[u8],
    ) -> std::task::Poll<io::Result<usize>> {
        std::task::Poll::Ready(self.get_mut().write(buf))
    }

    fn poll_flush(
        self: std::pin::Pin<&mut Self>,
        _: &mut std::task::Context<'_>,
    ) -> std::task::Poll<io::Result<()>> {
        std::task::Poll::Ready(self.get_mut().flush())
    }

    fn poll_shutdown(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<io::Result<()>> {
        self.poll_flush(cx)
    }
}

/// The invocation's stdout.
pub fn stdout() -> Output {
    Output {
        remote: CURRENT.try_with(Arc::clone).ok(),
        stderr: false,
    }
}

/// The invocation's stderr.
pub fn stderr() -> Output {
    Output {
        remote: CURRENT.try_with(Arc::clone).ok(),
        stderr: true,
    }
}

/// A handle on the invocation's stdin.
pub struct Input {
    remote: Option<Arc<Invocation>>,
}

impl Input {
    /// Whether stdin is a terminal.
    pub fn is_terminal(&self) -> bool {
        match &self.remote {
            Some(current) => current.stdin.is_terminal(),
            None => io::stdin().is_terminal(),
        }
    }

    /// Read one line, as [`std::io::Stdin::read_line`].
    pub fn read_line(&mut self, line: &mut String) -> io::Result<usize> {
        match self.remote.as_deref().map(|current| &current.stdin) {
            // Byte at a time: a buffered reader would swallow input the
            // client's next reader expects to find.
            Some(mut file) => {
                let mut bytes = Vec::new();
                let mut byte = [0u8; 1];
                loop {
                    match file.read(&mut byte)? {
                        0 => break,
                        _ => {
                            bytes.push(byte[0]);
                            if byte[0] == b'\n' {
                                break;
                            }
                        }
                    }
                }
                let text = String::from_utf8(bytes)
                    .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
                line.push_str(&text);
                Ok(text.len())
            }
            None => io::stdin().read_line(line),
        }
    }
}

impl Read for Input {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self.remote.as_deref().map(|current| &current.stdin) {
            Some(mut file) => file.read(buf),
            None => io::stdin().read(buf),
        }
    }
}

/// The invocation's stdin.
pub fn stdin() -> Input {
    Input {
        remote: CURRENT.try_with(Arc::clone).ok(),
    }
}

/// Read all of stdin without blocking the async runtime.
pub async fn read_stdin_to_end() -> io::Result<Vec<u8>> {
    let mut input = stdin();
    tokio::task::spawn_blocking(move || {
        let mut bytes = Vec::new();
        input.read_to_end(&mut bytes).map(|_| bytes)
    })
    .await
    .map_err(io::Error::other)?
}

#[doc(hidden)]
pub fn print_out(args: std::fmt::Arguments<'_>) {
    let _ = stdout().write_fmt(args);
}

#[doc(hidden)]
pub fn print_err(args: std::fmt::Arguments<'_>) {
    let _ = stderr().write_fmt(args);
}

/// [`std::print!`] to the invocation's stdout.
#[macro_export]
macro_rules! print {
    ($($arg:tt)*) => { $crate::invocation::print_out(format_args!($($arg)*)) };
}

/// [`std::println!`] to the invocation's stdout.
#[macro_export]
macro_rules! println {
    () => { $crate::invocation::print_out(format_args!("\n")) };
    ($($arg:tt)*) => {
        $crate::invocation::print_out(format_args!("{}\n", format_args!($($arg)*)))
    };
}

/// [`std::eprint!`] to the invocation's stderr.
#[macro_export]
macro_rules! eprint {
    ($($arg:tt)*) => { $crate::invocation::print_err(format_args!($($arg)*)) };
}

/// [`std::eprintln!`] to the invocation's stderr.
#[macro_export]
macro_rules! eprintln {
    () => { $crate::invocation::print_err(format_args!("\n")) };
    ($($arg:tt)*) => {
        $crate::invocation::print_err(format_args!("{}\n", format_args!($($arg)*)))
    };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[dialog_common::test]
    async fn it_keeps_a_spawned_task_on_the_client_streams() {
        let (mut reader, writer) = io::pipe().unwrap();
        let null = || File::open("/dev/null").unwrap();
        let invocation = Invocation::new(
            PathBuf::from("/"),
            HashMap::new(),
            null(),
            File::from(std::os::fd::OwnedFd::from(writer)),
            null(),
        )
        .unwrap();
        invocation
            .scope(async {
                println!("from the command");
                spawn(async { println!("from a task it spawned") })
                    .await
                    .unwrap();
            })
            .await;
        // The command is over: nothing holds the client's stdout open.
        let mut out = String::new();
        reader.read_to_string(&mut out).unwrap();
        assert_eq!(out, "from the command\nfrom a task it spawned\n");
    }
}
