//! The process that runs `tonk`'s space commands, kept up between them.
//!
//! Every command that opens a space opens it cold: the profile, the site,
//! the branch and its nodes. The daemon keeps them open, so a command only
//! pays for its own work. One binary is both: a command first tries the
//! daemon's socket; when none answers and none is running, it starts one —
//! itself, re-executed as `tonk daemon run`, detached in a session of its
//! own — and connects to it. The daemon leaves once nothing has used it for
//! an idle period. This follows sapling's daemon (dialog-db/sapling, PDD001):
//! the instance lock alone says whether a daemon runs, a socket is only
//! bound by the daemon that holds it, and only a failed connect makes a
//! client start one.
//!
//! The client sends its arguments, working directory and environment, and
//! passes its stdin, stdout and stderr over the socket, so the command reads
//! and writes the client's own streams (see [`crate::invocation`]); the
//! daemon answers with the exit code. Commands run side by side, each in its
//! own task; writers to one branch take turns ([`crate::queue`]).
//!
//! Nothing depends on the daemon for correctness. A client that cannot
//! reach or start one, or runs with `TONK_DAEMON=0`, runs the command
//! itself, ordered by the same per-branch turns.
//!
//! One daemon serves one profile: its socket, in a private runtime
//! directory, is named by a hash of the environment that selects the
//! profile. A client of another build is answered "leaving": the daemon
//! stops taking commands, finishes the ones it runs and exits, and the
//! client starts one of its own build.
use std::{
    collections::HashMap,
    ffi::OsString,
    fs::File,
    io::{self, Read as _, Write as _},
    os::{
        fd::{AsFd as _, FromRawFd as _, OwnedFd},
        unix::{ffi::OsStringExt as _, fs::MetadataExt as _, net::UnixStream},
    },
    path::{Path, PathBuf},
    sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    },
    time::{Duration, Instant, UNIX_EPOCH},
};

/// The stack of each thread of the daemon, in bytes: what the main thread has,
/// which a command runs on without a daemon. A thread's own default is a
/// quarter of it, and a document that seeds a space takes more than that.
pub const STACK: usize = 8 * 1024 * 1024;

/// How long a daemon nothing uses stays up, unless `TONK_DAEMON_IDLE_SECS`
/// says otherwise.
pub const DEFAULT_IDLE: Duration = Duration::from_secs(300);
/// How long a client tries to reach a daemon — waiting out one that is
/// starting or stopping, starting one when none runs — before it runs the
/// command itself. Longer than a daemon's longest stop, so a client that
/// arrives as one leaves reaches the next.
const START_DEADLINE: Duration = Duration::from_secs(10);
const FIRST_BACKOFF: Duration = Duration::from_millis(2);
const LAST_BACKOFF: Duration = Duration::from_millis(250);
/// Starts a client attempts before it concludes no daemon can run here.
const MAX_STARTS: u32 = 3;
/// How long a stopping daemon lets the commands it runs finish after a
/// signal before it exits regardless.
const GRACE: Duration = Duration::from_secs(5);
const _: () = assert!(START_DEADLINE.as_secs() >= GRACE.as_secs() + 3);
/// How long a connection may take to send its request.
const REQUEST_WAIT: Duration = Duration::from_secs(10);
/// How long a daemon retries the data lock: after a crash the kernel
/// releases the two locks in no promised order.
const DATA_LOCK_RETRY: Duration = Duration::from_secs(1);
/// `sockaddr_un` holds 108 bytes with the terminating NUL.
const SOCKET_PATH_MAX: usize = 107;
/// Environment that selects the profile and where its data lives, so a
/// daemon started under one value never serves a command run under another.
const KEYED_ENV: &[&str] = &[
    "HOME",
    "XDG_DATA_HOME",
    "TONK_SPACES_STATE",
    "TONK_UNSAFE_ALLOW_DEVICE_ROOT",
];
/// A daemon that lost the start race exits with this (`EX_TEMPFAIL`).
pub const EXIT_ALREADY_RUNNING: i32 = 75;
/// A daemon that cannot use its runtime or data directory exits with this
/// (`EX_CONFIG`).
pub const EXIT_CONFIG: i32 = 78;

/// Whether commands use a daemon: on unless `TONK_DAEMON` is `0`, `false`,
/// `no` or `off`.
pub fn enabled() -> bool {
    !std::env::var("TONK_DAEMON").is_ok_and(|value| {
        matches!(
            value.trim().to_ascii_lowercase().as_str(),
            "0" | "false" | "no" | "off"
        )
    })
}

/// How long an idle daemon stays up.
pub fn idle_period() -> Duration {
    std::env::var("TONK_DAEMON_IDLE_SECS")
        .ok()
        .and_then(|value| value.trim().parse::<f64>().ok())
        .filter(|secs| secs.is_finite() && *secs >= 0.0)
        .map(Duration::from_secs_f64)
        .unwrap_or(DEFAULT_IDLE)
}

/// This binary's build: its version and when it was installed. A later
/// install is a different build even under one version.
pub fn build_stamp() -> &'static str {
    static STAMP: OnceLock<String> = OnceLock::new();
    STAMP.get_or_init(|| {
        let installed = std::env::current_exe()
            .and_then(std::fs::metadata)
            .and_then(|meta| meta.modified())
            .ok()
            .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
            .map(|age| age.as_nanos())
            .unwrap_or(0);
        format!("{}+{installed}", env!("CARGO_PKG_VERSION"))
    })
}

/// The private directory the daemon's socket and lock live in:
/// `TONK_RUNTIME_DIR`, else `$XDG_RUNTIME_DIR/tonk`, else
/// `$TMPDIR/tonk-<uid>` or `/tmp/tonk-<uid>`.
pub fn runtime_dir() -> io::Result<PathBuf> {
    let absolute = |name: &str| {
        std::env::var_os(name)
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
    };
    if let Some(value) = std::env::var_os("TONK_RUNTIME_DIR").filter(|value| !value.is_empty()) {
        let path = PathBuf::from(value);
        if !path.is_absolute()
            || path.components().any(|c| {
                matches!(
                    c,
                    std::path::Component::ParentDir | std::path::Component::CurDir
                )
            })
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "TONK_RUNTIME_DIR must be an absolute path without `.` or `..`",
            ));
        }
        return Ok(path);
    }
    if let Some(xdg) = absolute("XDG_RUNTIME_DIR") {
        return Ok(xdg.join("tonk"));
    }
    let tmp = absolute("TMPDIR").unwrap_or_else(|| PathBuf::from("/tmp"));
    Ok(tmp.join(format!("tonk-{}", rustix::process::geteuid().as_raw())))
}

/// Check that `dir` is a directory only this user can use: not a symlink,
/// owned by this user, no access for group or others. The `/tmp` fallback
/// is shared with every user, so a directory someone else made there must
/// not be trusted.
fn check_private(dir: &Path) -> io::Result<()> {
    let meta = std::fs::symlink_metadata(dir)?;
    let unsafe_dir = |why: &str| {
        Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("{}: {why}", dir.display()),
        ))
    };
    if !meta.is_dir() {
        return unsafe_dir("not a directory");
    }
    if meta.uid() != rustix::process::geteuid().as_raw() {
        return unsafe_dir("owned by another user");
    }
    if meta.mode() & 0o077 != 0 {
        return unsafe_dir("open to other users");
    }
    Ok(())
}

/// Where this profile's daemon listens and holds its instance lock.
#[derive(Debug, Clone)]
pub struct Paths {
    /// The runtime directory.
    pub dir: PathBuf,
    /// The socket clients connect to.
    pub socket: PathBuf,
    /// The lock the one daemon for this profile holds while it runs.
    pub lock: PathBuf,
    /// The daemon's log: what it writes outside any command (a task a
    /// command left running, a failure of its own).
    pub log: PathBuf,
}

impl Paths {
    /// The paths for the profile this process's environment selects.
    pub fn current() -> io::Result<Self> {
        let mut key = blake3::Hasher::new();
        for name in KEYED_ENV {
            key.update(name.as_bytes());
            key.update(b"=");
            if let Some(value) = std::env::var_os(name) {
                key.update(value.as_encoded_bytes());
            }
            key.update(b"\0");
        }
        let name = key.finalize().to_hex();
        let dir = runtime_dir()?;
        let socket = dir.join(format!("{}.sock", &name[..16]));
        if socket.as_os_str().len() > SOCKET_PATH_MAX {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "the daemon's socket path {} is longer than {SOCKET_PATH_MAX} bytes",
                    socket.display()
                ),
            ));
        }
        let lock = dir.join(format!("{}.lock", &name[..16]));
        let log = dir.join(format!("{}.log", &name[..16]));
        Ok(Self {
            dir,
            socket,
            lock,
            log,
        })
    }
}

/// The profile's state directory. Its daemon holds a lock on the directory
/// itself, which keeps two daemons (from two runtime directories) off one
/// profile and creates nothing in it.
fn data_lock_path() -> io::Result<PathBuf> {
    let store = crate::space::SpaceStore::open().map_err(io::Error::other)?;
    Ok(store.root().to_owned())
}

fn open_lock(path: &Path, create: bool) -> io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt as _;
    let mut options = std::fs::OpenOptions::new();
    options
        .read(true)
        .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32);
    if create {
        options.write(true).create(true).truncate(false).mode(0o600);
    }
    options.open(path)
}

/// Whether a daemon holds the lock at `path`. A missing file is a free
/// lock. The probe takes a shared lock and drops it at once.
fn is_held(path: &Path) -> bool {
    let Ok(file) = open_lock(path, false) else {
        return false;
    };
    match file.try_lock_shared() {
        Ok(()) => {
            let _ = file.unlock();
            false
        }
        Err(std::fs::TryLockError::WouldBlock) => true,
        Err(std::fs::TryLockError::Error(_)) => false,
    }
}

// ---------------------------------------------------------------------------
// Wire

/// What a client asks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// Run a command with the client's streams.
    Run,
    /// Keep the daemon up while this connection stays open.
    Lease,
    /// Report the daemon's state.
    Status,
}

impl Kind {
    fn byte(self) -> u8 {
        match self {
            Kind::Run => b'r',
            Kind::Lease => b'l',
            Kind::Status => b's',
        }
    }

    fn from_byte(byte: u8) -> Option<Self> {
        match byte {
            b'r' => Some(Kind::Run),
            b'l' => Some(Kind::Lease),
            b's' => Some(Kind::Status),
            _ => None,
        }
    }
}

/// One request: its kind, the client's build, and for a command the
/// arguments, working directory and environment.
#[derive(Debug)]
struct Request {
    kind: Kind,
    stamp: String,
    argv: Vec<OsString>,
    cwd: PathBuf,
    env: Vec<(OsString, OsString)>,
}

fn put(out: &mut Vec<u8>, bytes: &[u8]) {
    out.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
    out.extend_from_slice(bytes);
}

impl Request {
    /// The request framed: a `u32` length, then the kind byte and
    /// length-prefixed byte strings.
    fn encode(&self) -> Vec<u8> {
        let mut body = vec![self.kind.byte()];
        put(&mut body, self.stamp.as_bytes());
        put(&mut body, self.cwd.as_os_str().as_encoded_bytes());
        body.extend_from_slice(&(self.argv.len() as u32).to_le_bytes());
        for arg in &self.argv {
            put(&mut body, arg.as_encoded_bytes());
        }
        body.extend_from_slice(&(self.env.len() as u32).to_le_bytes());
        for (name, value) in &self.env {
            put(&mut body, name.as_encoded_bytes());
            put(&mut body, value.as_encoded_bytes());
        }
        let mut framed = (body.len() as u32).to_le_bytes().to_vec();
        framed.extend(body);
        framed
    }

    fn decode(body: &[u8]) -> Option<Self> {
        let mut cursor = Cursor { body, at: 0 };
        let kind = Kind::from_byte(cursor.take(1)?[0])?;
        let stamp = String::from_utf8(cursor.string()?).ok()?;
        let cwd = PathBuf::from(OsString::from_vec(cursor.string()?));
        let argc = cursor.count()?;
        let mut argv = Vec::with_capacity(argc.min(4096) as usize);
        for _ in 0..argc {
            argv.push(OsString::from_vec(cursor.string()?));
        }
        let envc = cursor.count()?;
        let mut env = Vec::with_capacity(envc.min(4096) as usize);
        for _ in 0..envc {
            let name = OsString::from_vec(cursor.string()?);
            let value = OsString::from_vec(cursor.string()?);
            env.push((name, value));
        }
        (cursor.at == body.len()).then_some(Self {
            kind,
            stamp,
            argv,
            cwd,
            env,
        })
    }
}

struct Cursor<'a> {
    body: &'a [u8],
    at: usize,
}

impl Cursor<'_> {
    fn take(&mut self, n: usize) -> Option<&[u8]> {
        let slice = self.body.get(self.at..self.at.checked_add(n)?)?;
        self.at += n;
        Some(slice)
    }

    fn count(&mut self) -> Option<u32> {
        Some(u32::from_le_bytes(self.take(4)?.try_into().ok()?))
    }

    fn string(&mut self) -> Option<Vec<u8>> {
        let n = self.count()? as usize;
        Some(self.take(n)?.to_vec())
    }
}

/// The daemon's answer to a command: one line.
const LEAVING: &str = "leaving";

// ---------------------------------------------------------------------------
// Client

/// What became of a command offered to the daemon.
#[derive(Debug)]
pub enum Forwarded {
    /// The daemon ran it; exit with this code.
    Exited(i32),
    /// The daemon did not run it; run it here.
    RunHere,
}

/// Offer the command `argv` to this profile's daemon, starting one if none
/// runs. Sends the process's working directory and environment and passes
/// its stdin, stdout and stderr, so the command reads and writes them.
pub fn forward(argv: Vec<OsString>) -> Forwarded {
    if !enabled() {
        return Forwarded::RunHere;
    }
    let Ok(paths) = Paths::current() else {
        return Forwarded::RunHere;
    };
    if paths.dir.exists() && check_private(&paths.dir).is_err() {
        return Forwarded::RunHere;
    }
    let Ok(cwd) = std::env::current_dir() else {
        return Forwarded::RunHere;
    };
    let request = Request {
        kind: Kind::Run,
        stamp: build_stamp().to_owned(),
        argv,
        cwd,
        env: std::env::vars_os().collect(),
    }
    .encode();
    let started = Instant::now();
    let mut backoff = FIRST_BACKOFF;
    let mut starts = 0;
    loop {
        if let Ok(stream) = UnixStream::connect(&paths.socket) {
            match exchange(stream, &request, &|url| webbrowser::open(url).is_ok()) {
                Exchange::Exited(code) => return Forwarded::Exited(code),
                Exchange::Lost(why) => {
                    eprintln!(
                        "error: the tonk daemon did not finish the command ({why}). If it \
                         was a write, query before repeating it."
                    );
                    return Forwarded::Exited(crate::ExitCode::IoError.into_raw());
                }
                // Nothing ran: the daemon is leaving, or closed before it
                // read the request. Wait for it to go.
                Exchange::NotRun => {}
            }
        } else if !is_held(&paths.lock) {
            // No daemon runs. One running against this profile from
            // another runtime directory keeps a new one from starting.
            if data_lock_path().is_ok_and(|path| is_held(&path)) || starts >= MAX_STARTS {
                return Forwarded::RunHere;
            }
            if start().is_err() {
                return Forwarded::RunHere;
            }
            starts += 1;
        }
        if started.elapsed() >= START_DEADLINE {
            return Forwarded::RunHere;
        }
        std::thread::sleep(backoff);
        backoff = (backoff * 2).min(LAST_BACKOFF);
    }
}

enum Exchange {
    Exited(i32),
    NotRun,
    Lost(String),
}

#[cfg(any(target_os = "linux", target_os = "android"))]
fn send_flags_nosignal() -> rustix::net::SendFlags {
    rustix::net::SendFlags::NOSIGNAL
}

#[cfg(not(any(target_os = "linux", target_os = "android")))]
fn send_flags_nosignal() -> rustix::net::SendFlags {
    rustix::net::SendFlags::empty()
}

fn exchange(stream: UnixStream, request: &[u8], open: &dyn Fn(&str) -> bool) -> Exchange {
    use rustix::net::{SendAncillaryBuffer, SendAncillaryMessage, SendFlags, sendmsg};
    let (stdin, stdout, stderr) = (std::io::stdin(), std::io::stdout(), std::io::stderr());
    let fds = [stdin.as_fd(), stdout.as_fd(), stderr.as_fd()];
    let mut space = [std::mem::MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(3))];
    let mut control = SendAncillaryBuffer::new(&mut space);
    if !control.push(SendAncillaryMessage::ScmRights(&fds)) {
        return Exchange::NotRun;
    }
    // The descriptors travel with the first bytes sent.
    let sent = match sendmsg(
        &stream,
        &[io::IoSlice::new(request)],
        &mut control,
        // A Rust binary ignores SIGPIPE already; Linux can also say so
        // per call.
        if cfg!(any(target_os = "linux", target_os = "android")) {
            send_flags_nosignal()
        } else {
            SendFlags::empty()
        },
    ) {
        Ok(sent) if sent > 0 => sent,
        _ => return Exchange::NotRun,
    };
    let mut writer = &stream;
    if writer.write_all(&request[sent..]).is_err() {
        return Exchange::NotRun;
    }
    // Lines until the exit code: a browser the command asks this process to
    // open, from where the user is, answered as it went.
    let mut reader = io::BufReader::new(&stream);
    loop {
        let mut line = String::new();
        match io::BufRead::read_line(&mut reader, &mut line) {
            Ok(0) => return Exchange::Lost("it closed the connection".into()),
            Ok(_) => {}
            Err(error) => return Exchange::Lost(error.to_string()),
        }
        let line = line.trim_end();
        if let Some(url) = line.strip_prefix("open ") {
            let answer: &[u8] = if open(url) { b"opened\n" } else { b"failed\n" };
            let mut writer = &stream;
            let _ = writer.write_all(answer);
            continue;
        }
        if line == LEAVING {
            return Exchange::NotRun;
        }
        return match line.parse::<i32>() {
            Ok(code) => Exchange::Exited(code),
            Err(_) => Exchange::Lost(format!("it answered {line:?}")),
        };
    }
}

/// Start a daemon for this profile: this binary, re-executed as `tonk
/// daemon run`, detached from this process's session, terminal and
/// descriptors so it outlives the command and keeps no pipe of its open.
fn start() -> io::Result<()> {
    use std::os::unix::process::CommandExt as _;
    use std::process::Stdio;
    // On Linux the running image, even if the file was replaced since: the
    // daemon is always this client's build.
    let exe = if cfg!(target_os = "linux") {
        PathBuf::from("/proc/self/exe")
    } else {
        std::env::current_exe()?
    };
    let mut command = std::process::Command::new(exe);
    command
        .arg0("tonk")
        .args(["daemon", "run"])
        .current_dir("/")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    // SAFETY: between fork and exec only async-signal-safe calls are made:
    // setsid, fork, _exit, fcntl/close_range and signal, none of which
    // allocate or take locks.
    unsafe {
        command.pre_exec(detach);
    }
    let mut child = command.spawn()?;
    // `spawn` returned after the grandchild's exec; reap the intermediate
    // child, which exited at once.
    match child.wait() {
        Ok(_) => Ok(()),
        Err(error) if error.raw_os_error() == Some(rustix::io::Errno::CHILD.raw_os_error()) => {
            Ok(())
        }
        Err(error) => Err(error),
    }
}

/// Runs in the child between fork and exec: a new session, then a second
/// fork so the daemon is no session leader and can never acquire a
/// controlling terminal, then every inherited descriptor above stderr
/// marked close-on-exec (a shell's pipe or a jobserver held open by the
/// daemon would keep its reader waiting for EOF).
fn detach() -> io::Result<()> {
    rustix::process::setsid()?;
    // SAFETY: called between fork and exec; the intermediate child exits
    // with `_exit` at once, running no destructors or atexit handlers.
    match unsafe { libc::fork() } {
        -1 => return Err(io::Error::last_os_error()),
        0 => {}
        _ => unsafe { libc::_exit(0) },
    }
    close_inherited_on_exec();
    // SAFETY: restoring the default disposition is async-signal-safe.
    unsafe {
        libc::signal(libc::SIGCHLD, libc::SIG_DFL);
    }
    Ok(())
}

fn close_inherited_on_exec() {
    #[cfg(target_os = "linux")]
    {
        // SAFETY: close_range with CLOEXEC only sets flags.
        let done = unsafe {
            libc::syscall(
                libc::SYS_close_range,
                3u32,
                u32::MAX,
                libc::CLOSE_RANGE_CLOEXEC,
            )
        } == 0;
        if done {
            return;
        }
    }
    // SAFETY: getrlimit and fcntl are async-signal-safe.
    let mut limit = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    let top = if unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) } == 0 {
        limit.rlim_cur.min(1 << 16) as i32
    } else {
        1024
    };
    for fd in 3..top {
        unsafe {
            let flags = libc::fcntl(fd, libc::F_GETFD);
            if flags >= 0 {
                libc::fcntl(fd, libc::F_SETFD, flags | libc::FD_CLOEXEC);
            }
        }
    }
}

/// Ask this profile's daemon for its state, without starting one: `None`
/// when none runs.
pub fn status() -> Option<String> {
    let paths = Paths::current().ok()?;
    let mut stream = UnixStream::connect(&paths.socket).ok()?;
    let request = Request {
        kind: Kind::Status,
        stamp: build_stamp().to_owned(),
        argv: Vec::new(),
        cwd: PathBuf::from("/"),
        env: Vec::new(),
    };
    stream.write_all(&request.encode()).ok()?;
    let mut answer = String::new();
    stream.read_to_string(&mut answer).ok()?;
    Some(answer)
}

/// Hold this profile's daemon up until the returned connection is dropped,
/// starting one if none runs. `None` when none could be reached.
pub fn lease() -> Option<UnixStream> {
    let paths = Paths::current().ok()?;
    let started = Instant::now();
    let mut backoff = FIRST_BACKOFF;
    let mut starts = 0;
    loop {
        if let Ok(mut stream) = UnixStream::connect(&paths.socket) {
            let request = Request {
                kind: Kind::Lease,
                stamp: build_stamp().to_owned(),
                argv: Vec::new(),
                cwd: PathBuf::from("/"),
                env: Vec::new(),
            };
            if stream.write_all(&request.encode()).is_ok() {
                let mut line = [0u8; 7];
                if stream.read_exact(&mut line).is_ok() && &line == b"leased\n" {
                    return Some(stream);
                }
            }
        } else if !is_held(&paths.lock) && starts < MAX_STARTS {
            start().ok()?;
            starts += 1;
        }
        if started.elapsed() >= START_DEADLINE {
            return None;
        }
        std::thread::sleep(backoff);
        backoff = (backoff * 2).min(LAST_BACKOFF);
    }
}

/// Stop this profile's daemon, if one runs, and wait until it has gone.
/// Returns whether one was running.
pub fn stop() -> io::Result<bool> {
    let paths = Paths::current()?;
    if !is_held(&paths.lock) {
        return Ok(false);
    }
    let mut pid = String::new();
    open_lock(&paths.lock, false)?.read_to_string(&mut pid)?;
    let pid = pid
        .trim()
        .parse::<i32>()
        .ok()
        .and_then(rustix::process::Pid::from_raw)
        .ok_or_else(|| io::Error::other("the daemon's lock names no process"))?;
    rustix::process::kill_process(pid, rustix::process::Signal::TERM)?;
    let deadline = Instant::now() + START_DEADLINE;
    while is_held(&paths.lock) {
        if Instant::now() >= deadline {
            return Err(io::Error::other("the daemon did not stop"));
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    Ok(true)
}

// ---------------------------------------------------------------------------
// Daemon

/// The spaces a daemon keeps open between commands, by site directory.
pub mod sites {
    use std::{
        collections::HashMap,
        path::{Path, PathBuf},
        sync::{Arc, Mutex, OnceLock},
    };

    use crate::site::TonkSite;

    /// What an open site was opened against: its directory and the
    /// profile's registry. A space removed and made again, or a registry
    /// rewritten (a space added, moved or re-linked), opens afresh.
    type Opened = (Option<(u64, u64)>, Option<(u64, u64, i64, i64)>);

    type Open = Mutex<HashMap<PathBuf, (Opened, Arc<TonkSite>)>>;

    fn open() -> &'static Open {
        static OPEN: OnceLock<Open> = OnceLock::new();
        OPEN.get_or_init(Default::default)
    }

    fn opened(root: &Path, registry: &Path) -> Opened {
        use std::os::unix::fs::MetadataExt as _;
        (
            std::fs::metadata(root).ok().map(|m| (m.dev(), m.ino())),
            std::fs::metadata(registry)
                .ok()
                .map(|m| (m.ino(), m.size(), m.mtime(), m.mtime_nsec())),
        )
    }

    /// The open site for `root`, when this daemon has one that is still
    /// current against `registry`.
    pub fn get(root: &Path, registry: &Path) -> Option<Arc<TonkSite>> {
        let now = opened(root, registry);
        let mut open = open().lock().expect("open sites");
        match open.get(root) {
            Some((then, site)) if *then == now && now.0.is_some() => Some(site.clone()),
            Some(_) => {
                open.remove(root);
                None
            }
            None => None,
        }
    }

    /// Keep `site` open for later commands.
    pub fn put(root: &Path, registry: &Path, site: Arc<TonkSite>) {
        let now = opened(root, registry);
        open()
            .lock()
            .expect("open sites")
            .insert(root.to_owned(), (now, site));
    }

    /// The open site for `root`, whatever has changed since it was opened.
    pub fn find(root: &Path) -> Option<Arc<TonkSite>> {
        open()
            .lock()
            .expect("open sites")
            .get(root)
            .map(|(_, site)| site.clone())
    }
}

/// Runs one forwarded command: its arguments, with the invocation already
/// in scope. Returns its exit code. The future runs on the command's own
/// thread, so it need not be `Send`.
pub type Handler =
    Arc<dyn Fn(Vec<OsString>) -> std::pin::Pin<Box<dyn Future<Output = i32>>> + Send + Sync>;

/// Work the daemon carries on beside the commands, on a thread of its own.
pub trait Background: Send + Sync {
    /// Do the work until the daemon stops.
    fn run(&self) -> std::pin::Pin<Box<dyn Future<Output = ()> + '_>>;
    /// Whether work is waiting that keeps the daemon up.
    fn pending(&self) -> bool;
    /// Finish waiting work before the daemon exits.
    fn flush(&self) -> std::pin::Pin<Box<dyn Future<Output = ()> + '_>>;
}

thread_local! {
    static AFTER_REPLY: std::cell::RefCell<Vec<std::pin::Pin<Box<dyn Future<Output = ()>>>>> =
        std::cell::RefCell::default();
}

/// Run `work` once the client has its exit code: what a command does that
/// tells its client nothing (a telemetry flush, a release check). Outside
/// the daemon it runs at once.
pub async fn after_reply(work: std::pin::Pin<Box<dyn Future<Output = ()>>>) {
    if crate::invocation::is_remote() {
        AFTER_REPLY.with_borrow_mut(|after| after.push(work));
    } else {
        work.await;
    }
}

static RETIRING: AtomicBool = AtomicBool::new(false);

/// The profile changed under this process: a daemon finishes what it runs
/// and leaves, so the next command opens the profile afresh; a command run
/// here stops the daemon, if one runs.
pub fn retire() {
    if crate::invocation::is_remote() {
        RETIRING.store(true, Ordering::SeqCst);
    } else {
        let _ = stop();
    }
}

struct Load {
    in_flight: AtomicUsize,
    leases: AtomicUsize,
    served: AtomicU64,
    last: std::sync::Mutex<Instant>,
    leaving: AtomicBool,
    stopping: tokio::sync::watch::Sender<bool>,
}

impl Load {
    fn enter(&self) {
        self.in_flight.fetch_add(1, Ordering::SeqCst);
    }

    /// A connection ended; `used` when it ran a command or held a lease,
    /// which restarts the idle period. A status probe does not.
    fn leave(&self, used: bool) {
        if used {
            *self.last.lock().expect("load") = Instant::now();
        }
        self.in_flight.fetch_sub(1, Ordering::SeqCst);
    }

    fn idle_for(&self) -> Duration {
        self.last.lock().expect("load").elapsed()
    }

    fn stopping(&self) -> bool {
        *self.stopping.borrow()
    }
}

/// Run the daemon until it is idle, signalled, or replaced. Returns the
/// process exit code. Call it on a multi-threaded runtime: every
/// connection is answered on a thread of its own, driven by that runtime,
/// so a command that blocks — on a file lock another command holds —
/// holds up only itself.
pub async fn run(handler: Handler, background: Arc<dyn Background>) -> i32 {
    // SAFETY: umask only changes this process's file creation mask.
    unsafe {
        libc::umask(0o077);
    }
    use tokio::signal::unix::{SignalKind, signal};
    // Catch signals before taking the lock, so a stop that finds the
    // daemon always stops it cleanly.
    let (Ok(mut term), Ok(mut int), Ok(mut hup)) = (
        signal(SignalKind::terminate()),
        signal(SignalKind::interrupt()),
        signal(SignalKind::hangup()),
    ) else {
        return crate::ExitCode::IoError.into_raw();
    };
    let Ok(paths) = Paths::current() else {
        return EXIT_CONFIG;
    };
    if let Err(error) = std::fs::create_dir(&paths.dir)
        && error.kind() != io::ErrorKind::AlreadyExists
    {
        return EXIT_CONFIG;
    }
    {
        use std::os::unix::fs::PermissionsExt as _;
        // A umask can turn mkdir's 0700 into less; only an owned directory
        // is changed, and only to tighten it.
        if let Ok(meta) = std::fs::symlink_metadata(&paths.dir)
            && meta.is_dir()
            && meta.uid() == rustix::process::geteuid().as_raw()
        {
            let _ = std::fs::set_permissions(&paths.dir, std::fs::Permissions::from_mode(0o700));
        }
    }
    if check_private(&paths.dir).is_err() {
        return EXIT_CONFIG;
    }
    let Ok(instance) = open_lock(&paths.lock, true) else {
        return EXIT_CONFIG;
    };
    match instance.try_lock() {
        Ok(()) => {}
        Err(std::fs::TryLockError::WouldBlock) => return EXIT_ALREADY_RUNNING,
        Err(std::fs::TryLockError::Error(_)) => return crate::ExitCode::IoError.into_raw(),
    }
    let instance = Locked(instance);
    let _ = instance.0.set_len(0);
    let _ = (&instance.0).write_all(format!("{}\n", std::process::id()).as_bytes());
    let lock_identity = instance.0.metadata().map(|m| (m.dev(), m.ino())).ok();
    log_to(&paths.log);
    // The profile's lock, once the profile exists: a daemon creates
    // nothing in it, so a command that is refused leaves no state behind.
    let Ok(data_path) = data_lock_path() else {
        return EXIT_CONFIG;
    };
    let mut data = match data_lock(&data_path) {
        Ok(data) => data,
        Err(_) => return EXIT_CONFIG,
    };
    let mut data_identity = data
        .as_ref()
        .and_then(|data| data.0.metadata().ok())
        .map(|m| (m.dev(), m.ino()));
    // This daemon holds the lock, so a socket file there is a dead one's.
    if std::fs::symlink_metadata(&paths.socket).is_ok_and(|meta| {
        use std::os::unix::fs::FileTypeExt as _;
        meta.file_type().is_socket()
    }) {
        let _ = std::fs::remove_file(&paths.socket);
    }
    let Ok(listener) = tokio::net::UnixListener::bind(&paths.socket) else {
        return crate::ExitCode::IoError.into_raw();
    };
    {
        use std::os::unix::fs::PermissionsExt as _;
        let _ = std::fs::set_permissions(&paths.socket, std::fs::Permissions::from_mode(0o600));
    }
    let socket_identity = std::fs::metadata(&paths.socket)
        .map(|m| (m.dev(), m.ino()))
        .ok();
    let load = Arc::new(Load {
        in_flight: AtomicUsize::new(0),
        leases: AtomicUsize::new(0),
        served: AtomicU64::new(0),
        last: std::sync::Mutex::new(Instant::now()),
        leaving: AtomicBool::new(false),
        stopping: tokio::sync::watch::channel(false).0,
    });
    let runtime = tokio::runtime::Handle::current();
    let (stop_background, mut background_stops) = tokio::sync::watch::channel(false);
    let background_thread = {
        let (background, runtime) = (background.clone(), runtime.clone());
        std::thread::Builder::new()
            .name("tonk-sync".into())
            .stack_size(STACK)
            .spawn(move || {
                runtime.block_on(async {
                    tokio::select! {
                        () = background.run() => {}
                        _ = background_stops.wait_for(|stop| *stop) => {}
                    }
                    background.flush().await;
                });
            })
    };
    let connection = |stream: tokio::net::UnixStream, leaving_only: bool| {
        load.enter();
        let (load, handler, runtime) = (load.clone(), handler.clone(), runtime.clone());
        let spawned = std::thread::Builder::new()
            .name("tonk-command".into())
            .stack_size(STACK)
            .spawn({
                let load = load.clone();
                move || {
                    let used = runtime.block_on(async {
                        if leaving_only {
                            let _ = answer(stream, LEAVING).await;
                            false
                        } else {
                            serve(stream, &load, &handler).await
                        }
                    });
                    // What the command left for after its reply.
                    let after = AFTER_REPLY.with_borrow_mut(std::mem::take);
                    if !after.is_empty() {
                        runtime.block_on(futures_util::future::join_all(after));
                    }
                    load.leave(used);
                }
            });
        if spawned.is_err() {
            load.leave(false);
        }
    };
    let idle = idle_period();
    let mut tick = tokio::time::interval(Duration::from_millis(100));
    let mut signalled = false;
    loop {
        tokio::select! {
            accepted = listener.accept() => {
                if let Ok((stream, _)) = accepted {
                    connection(stream, false);
                }
            }
            _ = term.recv() => { signalled = true; break; }
            _ = int.recv() => { signalled = true; break; }
            _ = hup.recv() => { signalled = true; break; }
            _ = tick.tick() => {
                if RETIRING.load(Ordering::SeqCst) {
                    load.leaving.store(true, Ordering::SeqCst);
                }
                let in_flight = load.in_flight.load(Ordering::SeqCst);
                let leaving = load.leaving.load(Ordering::SeqCst);
                if leaving && in_flight == 0 {
                    break;
                }
                let quiet = in_flight == 0
                    && load.leases.load(Ordering::SeqCst) == 0
                    && !background.pending();
                if quiet && load.idle_for() >= idle {
                    break;
                }
                // No profile to keep open (never made, or removed with
                // the directory it lived in): nothing is warm.
                if quiet && data.is_none() && !data_path.is_dir() && load.idle_for() >= Duration::from_secs(1) {
                    break;
                }
                // The runtime directory was wiped or the lock replaced, so
                // a new daemon may already serve; or the profile was
                // removed, so there is nothing to serve.
                let identity = |path: &Path| {
                    std::fs::metadata(path).map(|m| (m.dev(), m.ino())).ok()
                };
                if identity(&paths.lock) != lock_identity
                    || (data.is_some() && identity(&data_path) != data_identity)
                {
                    signalled = true;
                    break;
                }
                if data.is_none() {
                    match data_lock(&data_path) {
                        Ok(Some(locked)) => {
                            data_identity = locked.0.metadata().ok().map(|m| (m.dev(), m.ino()));
                            data = Some(locked);
                        }
                        Ok(None) => {}
                        // Another daemon serves this profile.
                        Err(_) => load.leaving.store(true, Ordering::SeqCst),
                    }
                }
            }
        }
    }
    // Stop: new clients first find no socket, wait on the lock and start
    // the next daemon once this one releases it.
    if std::fs::metadata(&paths.socket)
        .map(|m| (m.dev(), m.ino()))
        .ok()
        == socket_identity
    {
        let _ = std::fs::remove_file(&paths.socket);
    }
    let _ = load.stopping.send(true);
    // Answer every client that connected before the socket went: nothing
    // of theirs ran, so they retry.
    while let Ok(Ok((stream, _))) = tokio::time::timeout(Duration::ZERO, listener.accept()).await {
        connection(stream, true);
    }
    drop(listener);
    let deadline = signalled.then(|| Instant::now() + GRACE);
    while load.in_flight.load(Ordering::SeqCst) > 0 {
        if deadline.is_some_and(|at| Instant::now() >= at) {
            break;
        }
        tokio::select! {
            // A second interrupt: leave now.
            _ = int.recv() => return 130,
            _ = term.recv() => {}
            _ = hup.recv() => {}
            _ = tokio::time::sleep(Duration::from_millis(10)) => {}
        }
    }
    let _ = stop_background.send(true);
    if let Ok(thread) = background_thread {
        let flushed = tokio::task::spawn_blocking(move || thread.join());
        let _ = tokio::time::timeout(START_DEADLINE, flushed).await;
    }
    drop(data);
    drop(instance);
    0
}

/// Log size past which a starting daemon moves the log aside.
const LOG_LIMIT: u64 = 1 << 20;

/// Point the daemon's stdout and stderr at its log, keeping the one before
/// as `.1` once the log grows past [`LOG_LIMIT`].
fn log_to(path: &Path) {
    if std::fs::metadata(path).is_ok_and(|meta| meta.len() > LOG_LIMIT) {
        let _ = std::fs::rename(path, path.with_extension("log.1"));
    }
    use std::os::unix::fs::OpenOptionsExt as _;
    let Ok(log) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(path)
    else {
        return;
    };
    for target in [std::io::stdout().as_fd(), std::io::stderr().as_fd()] {
        // SAFETY: stdout and stderr stay open for the process's life; dup2
        // replaces what they refer to without closing them.
        let mut target =
            unsafe { std::os::fd::OwnedFd::from_raw_fd(std::os::fd::AsRawFd::as_raw_fd(&target)) };
        let _ = rustix::io::dup2(log.as_fd(), &mut target);
        std::mem::forget(target);
    }
    eprintln!(
        "daemon {} started (build {})",
        std::process::id(),
        build_stamp()
    );
}

/// The daemon's log, for `tonk daemon log`: `None` when it has none.
pub fn log() -> Option<String> {
    std::fs::read_to_string(Paths::current().ok()?.log).ok()
}

/// A lock file held by this daemon, unlocked explicitly when dropped: a
/// child between fork and exec holds a copy of the descriptor, and closing
/// ours alone would keep the lock until that child execs.
struct Locked(File);

impl Drop for Locked {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

/// The lock on the profile's directory at `path`, or `None` while it does
/// not exist yet.
fn data_lock(path: &Path) -> io::Result<Option<Locked>> {
    if !path.is_dir() {
        return Ok(None);
    }
    let directory = open_lock(path, false)?;
    let deadline = Instant::now() + DATA_LOCK_RETRY;
    loop {
        match directory.try_lock() {
            Ok(()) => return Ok(Some(Locked(directory))),
            Err(std::fs::TryLockError::WouldBlock) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(std::fs::TryLockError::WouldBlock) => {
                return Err(io::Error::from(io::ErrorKind::WouldBlock));
            }
            Err(std::fs::TryLockError::Error(error)) => return Err(error),
        }
    }
}

async fn answer(stream: tokio::net::UnixStream, line: &str) -> io::Result<()> {
    use tokio::io::AsyncWriteExt as _;
    let mut stream = stream;
    stream.write_all(format!("{line}\n").as_bytes()).await?;
    stream.shutdown().await
}

/// Read one request and the descriptors that came with it.
async fn receive(stream: &tokio::net::UnixStream) -> io::Result<(Request, Vec<OwnedFd>)> {
    use rustix::net::{RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, recvmsg};
    let mut fds = Vec::new();
    let mut bytes = Vec::new();
    let mut buffer = vec![0u8; 64 * 1024];
    let mut want: Option<usize> = None;
    loop {
        stream.readable().await?;
        let mut space = [std::mem::MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(3))];
        let mut control = RecvAncillaryBuffer::new(&mut space);
        let read = stream.try_io(tokio::io::Interest::READABLE, || {
            recvmsg(
                stream,
                &mut [io::IoSliceMut::new(&mut buffer)],
                &mut control,
                RecvFlags::empty(),
            )
            .map_err(io::Error::from)
        });
        let read = match read {
            Ok(read) => read,
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => continue,
            Err(error) => return Err(error),
        };
        for message in control.drain() {
            if let RecvAncillaryMessage::ScmRights(received) = message {
                for fd in received {
                    // Not inherited by anything the daemon starts. (Linux
                    // could ask for this in the receive itself; macOS
                    // cannot.)
                    let _ = rustix::io::fcntl_setfd(&fd, rustix::io::FdFlags::CLOEXEC);
                    fds.push(fd);
                }
            }
        }
        if read.bytes == 0 {
            return Err(io::Error::from(io::ErrorKind::UnexpectedEof));
        }
        bytes.extend_from_slice(&buffer[..read.bytes]);
        if want.is_none() && bytes.len() >= 4 {
            want = Some(u32::from_le_bytes(bytes[..4].try_into().expect("4 bytes")) as usize + 4);
        }
        if let Some(want) = want
            && bytes.len() >= want
        {
            let request = Request::decode(&bytes[4..want])
                .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "malformed request"))?;
            return Ok((request, fds));
        }
    }
}

/// Answer one connection. Returns whether it used the daemon: ran a
/// command or held a lease.
async fn serve(stream: tokio::net::UnixStream, load: &Arc<Load>, handler: &Handler) -> bool {
    let (request, fds) = match tokio::time::timeout(REQUEST_WAIT, receive(&stream)).await {
        Ok(Ok(received)) => received,
        _ => return false,
    };
    match request.kind {
        Kind::Status => {
            let report = serde_json::json!({
                "pid": std::process::id(),
                "build": build_stamp(),
                "served": load.served.load(Ordering::SeqCst),
                "in_flight": load.in_flight.load(Ordering::SeqCst) - 1,
                "leases": load.leases.load(Ordering::SeqCst),
            });
            let _ = answer(stream, &report.to_string()).await;
            false
        }
        Kind::Lease => {
            lease_held(stream, load).await;
            true
        }
        Kind::Run if load.stopping() || load.leaving.load(Ordering::SeqCst) => {
            let _ = answer(stream, LEAVING).await;
            false
        }
        Kind::Run if request.stamp != build_stamp() => {
            // A client of another build: it starts its own daemon once this
            // one has finished what it runs and gone.
            load.leaving.store(true, Ordering::SeqCst);
            let _ = answer(stream, LEAVING).await;
            false
        }
        Kind::Run => {
            let mut fds = fds.into_iter();
            let (Some(stdin), Some(stdout), Some(stderr)) = (fds.next(), fds.next(), fds.next())
            else {
                let _ = answer(stream, LEAVING).await;
                return false;
            };
            let env: HashMap<OsString, OsString> = request.env.into_iter().collect();
            let Ok(invocation) = crate::invocation::Invocation::new(
                request.cwd,
                env,
                File::from(stdin),
                File::from(stdout),
                File::from(stderr),
            ) else {
                let _ = answer(stream, LEAVING).await;
                return false;
            };
            let (answered, answers) = std::sync::mpsc::channel();
            let invocation = match stream
                .as_fd()
                .try_clone_to_owned()
                .map(std::os::unix::net::UnixStream::from)
            {
                Ok(connection) => invocation.with_browser(crate::invocation::Browser {
                    connection,
                    answers: std::sync::Mutex::new(answers),
                }),
                Err(_) => invocation,
            };
            let invocation = Arc::new(invocation);
            load.served.fetch_add(1, Ordering::SeqCst);
            let (reading, writing) = stream.into_split();
            // A client that goes away (interrupted, killed) takes its
            // command with it, as when the command ran in its own process.
            let watching = tokio::spawn({
                let invocation = invocation.clone();
                async move {
                    hung_up(reading, answered).await;
                    invocation.cancel();
                }
            });
            let command = std::panic::AssertUnwindSafe(handler(request.argv));
            let code = invocation
                .scope_cancellable(async move {
                    use futures_util::FutureExt as _;
                    match command.catch_unwind().await {
                        Ok(code) => code,
                        Err(panic) => match panic.downcast::<crate::invocation::Exit>() {
                            Ok(exit) => exit.0,
                            Err(_) => {
                                eprintln!("error: the command failed inside the tonk daemon");
                                crate::ExitCode::IoError.into_raw()
                            }
                        },
                    }
                })
                .await;
            watching.abort();
            if let Some(code) = code {
                let mut writing = writing;
                use tokio::io::AsyncWriteExt as _;
                let _ = writing.write_all(format!("{code}\n").as_bytes()).await;
                let _ = writing.shutdown().await;
            }
            true
        }
    }
}

/// Wait until the client at the other end of `reading` hangs up, passing
/// on its answers to the browsers it was asked to open.
async fn hung_up(
    reading: tokio::net::unix::OwnedReadHalf,
    answered: std::sync::mpsc::Sender<bool>,
) {
    let mut buffer = [0u8; 256];
    let mut line = Vec::new();
    loop {
        if reading.readable().await.is_err() {
            return;
        }
        match reading.try_read(&mut buffer) {
            Ok(0) => return,
            Ok(n) => {
                for &byte in &buffer[..n] {
                    if byte != b'\n' {
                        line.push(byte);
                        continue;
                    }
                    match line.as_slice() {
                        b"opened" => drop(answered.send(true)),
                        b"failed" => drop(answered.send(false)),
                        _ => {}
                    }
                    line.clear();
                }
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
            Err(_) => return,
        }
    }
}

/// Count the connection as a lease until its holder hangs up or the daemon
/// stops.
async fn lease_held(stream: tokio::net::UnixStream, load: &Arc<Load>) {
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    if load.stopping() {
        let _ = answer(stream, LEAVING).await;
        return;
    }
    let mut stream = stream;
    load.leases.fetch_add(1, Ordering::SeqCst);
    if stream.write_all(b"leased\n").await.is_ok() {
        let mut stopping = load.stopping.subscribe();
        let mut byte = [0u8; 1];
        loop {
            tokio::select! {
                read = stream.read(&mut byte) => {
                    if !matches!(read, Ok(n) if n > 0) { break; }
                }
                _ = stopping.changed() => {
                    let _ = stream.write_all(b"shutting-down\n").await;
                    break;
                }
            }
        }
    }
    load.leases.fetch_sub(1, Ordering::SeqCst);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[dialog_common::test]
    fn it_frames_a_request_and_reads_it_back() {
        let request = Request {
            kind: Kind::Run,
            stamp: "1+2".into(),
            argv: vec!["tonk".into(), "eval".into(), "-c".into(), "x: 1".into()],
            cwd: PathBuf::from("/work"),
            env: vec![("A".into(), "b".into())],
        };
        let framed = request.encode();
        let len = u32::from_le_bytes(framed[..4].try_into().unwrap()) as usize;
        assert_eq!(len + 4, framed.len());
        let back = Request::decode(&framed[4..]).unwrap();
        assert_eq!(back.kind, Kind::Run);
        assert_eq!(back.stamp, "1+2");
        assert_eq!(back.argv, request.argv);
        assert_eq!(back.cwd, request.cwd);
        assert_eq!(back.env, request.env);
        assert!(Request::decode(&framed[4..framed.len() - 1]).is_none());
    }

    #[dialog_common::test]
    fn it_has_the_client_open_a_browser_the_command_asks_for() {
        let (client, mut daemon) = UnixStream::pair().unwrap();
        let fake = std::thread::spawn(move || {
            let mut len = [0u8; 4];
            daemon.read_exact(&mut len).unwrap();
            let mut body = vec![0u8; u32::from_le_bytes(len) as usize];
            daemon.read_exact(&mut body).unwrap();
            daemon
                .write_all(b"open https://example.test/approve\n")
                .unwrap();
            let mut answer = [0u8; 7];
            daemon.read_exact(&mut answer).unwrap();
            daemon.write_all(b"0\n").unwrap();
            answer
        });
        let request = Request {
            kind: Kind::Run,
            stamp: build_stamp().to_owned(),
            argv: vec!["tonk".into(), "space".into(), "link".into()],
            cwd: PathBuf::from("/"),
            env: Vec::new(),
        }
        .encode();
        let opened = std::sync::Mutex::new(Vec::new());
        let outcome = exchange(client, &request, &|url| {
            opened.lock().unwrap().push(url.to_owned());
            true
        });
        assert!(matches!(outcome, Exchange::Exited(0)));
        assert_eq!(
            *opened.lock().unwrap(),
            vec!["https://example.test/approve".to_owned()]
        );
        assert_eq!(&fake.join().unwrap(), b"opened\n");
    }
}
