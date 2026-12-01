//! A process that keeps one space open between commands.
//!
//! Every `tonk` command opens its space on its own, so each starts cold.
//! For `tonk eval` with auto-sync off, a command instead asks its space's
//! daemon to evaluate the document, starting one when none is running. The
//! daemon keeps the space open, so the nodes recent writes touched stay
//! cached, and leaves after an idle period.
//!
//! Ordering does not depend on the daemon. The daemon writes through the
//! same per-branch turn as every other process ([`crate::queue`]), and a
//! command that cannot reach or start a daemon runs in-process as before.
//! Within the daemon, writes to one branch take turns on an async mutex:
//! a turn is shared by every task in one process, so it orders the daemon
//! against other processes, not its requests against each other.
//!
//! One daemon serves one space for one build and one environment: its
//! socket, under `<site>/daemon/`, is named by a hash of the binary's build
//! stamp and the environment the space is opened with, so a command never
//! reaches a daemon that would open its space differently, and a newer
//! build starts a daemon of its own.
use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    path::{Path, PathBuf},
    rc::Rc,
    sync::OnceLock,
    time::{Duration, Instant, UNIX_EPOCH},
};

use serde::{Deserialize, Serialize};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::{UnixListener, UnixStream},
};

use crate::Coded as _;
use crate::eval::{self, Options, Source};
use crate::output::Format;
use crate::site::TonkSite;

/// How long a daemon with no request in flight stays up, unless
/// `TONK_DAEMON_IDLE_SECS` says otherwise.
pub const DEFAULT_IDLE: Duration = Duration::from_secs(300);
/// How long a command waits for a daemon it started to answer before it
/// runs in-process.
const START_WAIT: Duration = Duration::from_secs(2);
/// Upper bound on one request, matching a long evaluation.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(180);
/// A Unix socket path longer than this does not fit `sockaddr_un` on every
/// platform; such a space runs in-process.
const MAX_SOCKET_PATH: usize = 100;
/// Environment that changes how a space is opened, so a daemon started under
/// one value never serves a command run under another.
const KEYED_ENV: &[&str] = &[
    "HOME",
    "XDG_DATA_HOME",
    "TONK_SPACES_STATE",
    "TONK_UNSAFE_ALLOW_DEVICE_ROOT",
];

/// Whether commands may use a daemon: on unless `TONK_DAEMON` is `0`,
/// `false`, `no` or `off`.
pub fn enabled() -> bool {
    !std::env::var("TONK_DAEMON").is_ok_and(|value| {
        matches!(
            value.trim().to_ascii_lowercase().as_str(),
            "0" | "false" | "no" | "off"
        )
    })
}

/// How long an idle daemon stays up.
fn idle_period() -> Duration {
    std::env::var("TONK_DAEMON_IDLE_SECS")
        .ok()
        .and_then(|value| value.trim().parse::<u64>().ok())
        .map(Duration::from_secs)
        .unwrap_or(DEFAULT_IDLE)
}

/// This binary's build: its version and when it was installed. A later
/// install is a different build even under one version.
fn build_stamp() -> &'static str {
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

/// Where a space's daemon listens and holds its instance lock.
#[derive(Debug, Clone)]
pub struct Paths {
    /// The socket commands connect to.
    pub socket: PathBuf,
    /// The lock the one daemon for this key holds while it serves.
    pub lock: PathBuf,
}

impl Paths {
    /// The daemon paths for the space at `site_root`, under this build and
    /// environment, or `None` when the socket path would be too long.
    pub fn for_site(site_root: &Path) -> Option<Self> {
        let mut key = blake3::Hasher::new();
        key.update(site_root.as_os_str().as_encoded_bytes());
        key.update(b"\0");
        key.update(build_stamp().as_bytes());
        for name in KEYED_ENV {
            key.update(b"\0");
            key.update(name.as_bytes());
            key.update(b"=");
            if let Some(value) = std::env::var_os(name) {
                key.update(value.as_encoded_bytes());
            }
        }
        let name = key.finalize().to_hex();
        let dir = site_root.join("daemon");
        let socket = dir.join(format!("{}.sock", &name[..16]));
        if socket.as_os_str().len() > MAX_SOCKET_PATH {
            return None;
        }
        let lock = dir.join(format!("{}.lock", &name[..16]));
        Some(Self { socket, lock })
    }
}

/// One `tonk eval` to run in the daemon.
#[derive(Debug, Serialize, Deserialize)]
pub struct Request {
    /// The build that sent it; a daemon of another build does not serve it.
    pub stamp: String,
    /// The document, as given to `-c`.
    pub text: String,
    /// `--json`.
    pub json: bool,
    /// `--quiet`.
    pub quiet: bool,
    /// `--dry-run`.
    pub dry_run: bool,
    /// `--home`.
    pub home: Option<String>,
}

impl Request {
    /// An inline eval from this build.
    pub fn eval(
        text: String,
        json: bool,
        quiet: bool,
        dry_run: bool,
        home: Option<String>,
    ) -> Self {
        Self {
            stamp: build_stamp().to_owned(),
            text,
            json,
            quiet,
            dry_run,
            home,
        }
    }
}

/// What the daemon answered.
#[derive(Debug, Serialize, Deserialize, Default)]
pub struct Response {
    /// What the command prints on stdout.
    pub stdout: String,
    /// What the command prints on stderr.
    pub stderr: String,
    /// The command's exit code.
    pub code: i32,
    /// The daemon is from another build and is leaving; nothing ran.
    #[serde(default)]
    pub stale: bool,
}

/// Why a request was not answered.
#[derive(Debug)]
pub enum CallError {
    /// No daemon could be reached or started; nothing was sent. The
    /// command runs in-process.
    Unavailable,
    /// The request was sent but no answer came, so it may have committed.
    Lost(String),
}

/// Ask the daemon for `site_root` to run `request`, starting one if none
/// answers.
pub async fn call(site_root: &Path, request: &Request) -> Result<Response, CallError> {
    let paths = Paths::for_site(site_root).ok_or(CallError::Unavailable)?;
    let stream = match UnixStream::connect(&paths.socket).await {
        Ok(stream) => stream,
        Err(_) => {
            start(site_root)?;
            connect_within(&paths.socket, START_WAIT)
                .await
                .ok_or(CallError::Unavailable)?
        }
    };
    let response = exchange(stream, request).await?;
    if response.stale {
        // A daemon of another build answered under this build's key: it
        // cannot happen unless the binary was replaced in place. Run here.
        return Err(CallError::Unavailable);
    }
    Ok(response)
}

/// Start a daemon for `site_root` in a session of its own, so it outlives
/// this command.
fn start(site_root: &Path) -> Result<(), CallError> {
    use std::os::unix::process::CommandExt as _;
    use std::process::Stdio;
    let exe = std::env::current_exe().map_err(|_| CallError::Unavailable)?;
    let mut command = std::process::Command::new(exe);
    command
        .arg("daemon")
        .arg("--site")
        .arg(site_root)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    // SAFETY: `setsid` is async-signal-safe and touches no memory shared
    // with the parent; it detaches the child from this command's session
    // and terminal, so the command's exit does not take the daemon with it.
    unsafe {
        command.pre_exec(|| {
            rustix::process::setsid().map_err(std::io::Error::from)?;
            Ok(())
        });
    }
    let mut child = command.spawn().map_err(|_| CallError::Unavailable)?;
    // Reap the launcher's exit status without waiting on the daemon: it
    // keeps running in its own session after this command exits.
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

async fn connect_within(socket: &Path, wait: Duration) -> Option<UnixStream> {
    let deadline = Instant::now() + wait;
    loop {
        if let Ok(stream) = UnixStream::connect(socket).await {
            return Some(stream);
        }
        if Instant::now() >= deadline {
            return None;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

async fn exchange(stream: UnixStream, request: &Request) -> Result<Response, CallError> {
    let (read, mut write) = stream.into_split();
    let mut line = serde_json::to_string(request).map_err(|_| CallError::Unavailable)?;
    line.push('\n');
    write
        .write_all(line.as_bytes())
        .await
        .map_err(|_| CallError::Unavailable)?;
    let mut answer = String::new();
    let lost = |why: &str| CallError::Lost(why.to_owned());
    match tokio::time::timeout(REQUEST_TIMEOUT, BufReader::new(read).read_line(&mut answer)).await {
        Ok(Ok(read)) if read > 0 => {}
        Ok(Ok(_)) => return Err(lost("the daemon closed the connection")),
        Ok(Err(error)) => return Err(lost(&error.to_string())),
        Err(_) => return Err(lost("the daemon did not answer in time")),
    }
    serde_json::from_str(&answer).map_err(|error| lost(&error.to_string()))
}

/// Serve the space at `site_root` until idle. Returns at once when another
/// daemon for the same key already serves it.
pub async fn serve(site_root: &Path) -> anyhow::Result<()> {
    let paths = Paths::for_site(site_root)
        .ok_or_else(|| anyhow::anyhow!("the daemon's socket path is too long"))?;
    std::fs::create_dir_all(paths.socket.parent().expect("socket has a parent"))?;
    let Some(_instance) = instance_lock(&paths.lock)? else {
        return Ok(());
    };
    let site = TonkSite::open_with(site_root, site_config(site_root)?).await?;
    // We hold the instance lock, so any socket file is a dead daemon's.
    let _ = std::fs::remove_file(&paths.socket);
    let listener = UnixListener::bind(&paths.socket)?;
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&paths.socket, std::fs::Permissions::from_mode(0o600))?;
    }
    let state = Rc::new(State {
        site,
        branches: RefCell::default(),
        last: Cell::new(Instant::now()),
        active: Cell::new(0),
        leaving: Cell::new(false),
    });
    let idle = idle_period();
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            let accepting = {
                let state = state.clone();
                tokio::task::spawn_local(async move {
                    while let Ok((stream, _)) = listener.accept().await {
                        let state = state.clone();
                        tokio::task::spawn_local(async move { answer(&state, stream).await });
                    }
                })
            };
            loop {
                tokio::time::sleep(Duration::from_millis(200)).await;
                let quiet = state.active.get() == 0 && state.last.get().elapsed() >= idle;
                if quiet || state.leaving.get() || !site_root.exists() {
                    break;
                }
            }
            // Stop taking requests before the lock is released, so a command
            // that connects from now on starts the next daemon.
            accepting.abort();
            let _ = std::fs::remove_file(&paths.socket);
            while state.active.get() > 0 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await;
    Ok(())
}

/// The daemon's lock for this key, waiting briefly for a daemon that is
/// leaving; `None` when another daemon holds it.
fn instance_lock(path: &Path) -> anyhow::Result<Option<std::fs::File>> {
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path)?;
    let deadline = Instant::now() + START_WAIT;
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(Some(file)),
            Err(std::fs::TryLockError::WouldBlock) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(std::fs::TryLockError::WouldBlock) => return Ok(None),
            Err(std::fs::TryLockError::Error(error)) => return Err(error.into()),
        }
    }
}

/// The configuration a command opens this space with (see the CLI's
/// `open_selected`): a space linked from a browser keeps its own signer.
fn site_config(site_root: &Path) -> anyhow::Result<crate::site::SiteConfig> {
    let mut config = crate::site::default_config()?;
    if crate::space_link::uses_local_authority(site_root)? {
        config.require_account = false;
        config.provision_account_spaces = false;
    }
    Ok(config)
}

struct State {
    site: TonkSite,
    /// One mutex per branch, so the daemon's writes to a branch take turns.
    branches: RefCell<HashMap<String, Rc<tokio::sync::Mutex<()>>>>,
    last: Cell<Instant>,
    active: Cell<usize>,
    leaving: Cell<bool>,
}

impl State {
    fn branch(&self, name: &str) -> Rc<tokio::sync::Mutex<()>> {
        self.branches
            .borrow_mut()
            .entry(name.to_owned())
            .or_default()
            .clone()
    }
}

async fn answer(state: &State, stream: UnixStream) {
    state.active.set(state.active.get() + 1);
    let (read, mut write) = stream.into_split();
    let mut line = String::new();
    let response = match BufReader::new(read).read_line(&mut line).await {
        Ok(read) if read > 0 => match serde_json::from_str::<Request>(&line) {
            Ok(request) if request.stamp != build_stamp() => {
                state.leaving.set(true);
                Response {
                    stale: true,
                    ..Response::default()
                }
            }
            Ok(request) => run(state, request).await,
            Err(error) => Response {
                stderr: format!("error: the daemon could not read the request: {error}\n"),
                code: crate::ExitCode::IoError.into_raw(),
                ..Response::default()
            },
        },
        _ => {
            state.active.set(state.active.get() - 1);
            return;
        }
    };
    if let Ok(mut reply) = serde_json::to_string(&response) {
        reply.push('\n');
        let _ = write.write_all(reply.as_bytes()).await;
    }
    state.last.set(Instant::now());
    state.active.set(state.active.get() - 1);
}

async fn run(state: &State, request: Request) -> Response {
    let site = &state.site;
    let sources = vec![Source::Inline(request.text)];
    let options = Options {
        format: if request.json {
            Format::Json
        } else {
            Format::Notation
        },
        quiet: request.quiet,
        dry_run: request.dry_run,
        home: request.home,
    };
    // The branch handle stays cached between requests; another process may
    // have moved the head since, and a read must see it.
    if let Ok(session) = site.branch().await {
        let _ = session.handle().refresh(&site.operator).await;
    }
    let branch = if !options.dry_run && eval::may_write(&sources).await {
        crate::branches::active_name(site)
            .await
            .ok()
            .map(|name| state.branch(&name))
    } else {
        None
    };
    let _turn = match &branch {
        Some(branch) => Some(branch.lock().await),
        None => None,
    };
    let session = crate::auto_sync::WriteSession::begin(site, false).await;
    match eval::run_documents(site, sources, options).await {
        Ok(outcome) => {
            let report = session.finish(outcome.committed).await;
            Response {
                stdout: outcome.stdout,
                stderr: report.eval_warnings(),
                code: crate::ExitCode::Success.into_raw(),
                stale: false,
            }
        }
        Err(error) => Response {
            stdout: String::new(),
            stderr: format!("{error}\n"),
            code: error.exit_code().into_raw(),
            stale: false,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[dialog_common::test]
    fn it_keys_the_socket_by_space() {
        let a = Paths::for_site(Path::new("/s/a")).unwrap();
        let b = Paths::for_site(Path::new("/s/b")).unwrap();
        assert_ne!(a.socket, b.socket);
        assert_eq!(a.socket.parent(), Some(Path::new("/s/a/daemon")));
        assert_eq!(a.socket.with_extension("lock"), a.lock);
    }

    #[dialog_common::test]
    fn it_runs_in_process_when_the_socket_path_is_too_long() {
        let long = PathBuf::from(format!("/{}", "x".repeat(120)));
        assert!(Paths::for_site(&long).is_none());
    }

    #[dialog_common::test]
    fn it_round_trips_a_request() {
        let request = Request::eval("note:".into(), true, false, false, None);
        let line = serde_json::to_string(&request).unwrap();
        let back: Request = serde_json::from_str(&line).unwrap();
        assert_eq!(back.text, "note:");
        assert_eq!(back.stamp, build_stamp());
    }
}
