//! The daemon role, `sapling daemon start`. See PDD001, "One Daemon at a Time"
//! and "Stopping".
//!
//! The daemon serves HTTP/1.1 on a Unix domain socket in the runtime
//! directory. It starts in this order:
//!
//! 1. Take the instance lock, without a wait.
//! 2. Resolve the data directory, create it if it does not exist, and check
//!    it. See PDD002, "The Data Directory".
//! 3. Take the data lock, and try again for up to one second if it is held.
//!    See PDD002, "One Daemon for Each Data Directory", and `data_lock`.
//! 4. Raise the soft limit for open files to the hard limit.
//! 5. Delete a socket file that a crashed daemon left behind.
//! 6. Bind the socket and listen.
//! 7. Log that the daemon is ready.
//!
//! It stops on `SIGINT`, `SIGTERM`, or `SIGHUP`, or when the idle timer of a
//! daemon in exit-when-idle mode fires (see `activity`), in this order:
//!
//! 1. Delete the socket, so that no new client connects.
//! 2. Accept the connections that wait in the backlog, and stop accepting.
//! 3. Send `shutting-down` to each lease holder, and close the leases (see
//!    `lease`). Send `shutting-down` to each subscriber, and close the
//!    subscriptions (see `subscription`). A lease holder or a subscriber that
//!    does not read gets [`connections::LEASE_END_WAIT`] to take the end.
//! 4. Let the in-flight requests finish, for at most [`GRACE`]. A connection
//!    that has begun to send its request gets to send the rest, and gets its
//!    answer. A connection that has sent no byte gets
//!    [`connections::FIRST_BYTE_WAIT`] to begin. Then close the connections
//!    that remain.
//! 5. Close the Dialog DB storage, log the exit code, release the data lock,
//!    then release the instance lock, and exit with code `0`. The reverse of
//!    the start order means that a free instance lock after a graceful stop
//!    means a free data lock.
//!
//! If a store is still in use at step 5, which only a blocking task that
//! outlived the stop can cause, the daemon logs it, releases neither lock, and
//! exits. The kernel then releases both locks, as for a crash.
//!
//! A client that connected before step 1 gets its answer. A client that comes
//! after it finds no socket, waits for the lock, and starts a new daemon.
//!
//! Step 4 waits for the tasks of the connections, and not for the in-flight
//! count of `activity`. The count ends when hyper takes the last part of an
//! answer, and hyper can still hold the end of that answer in its write
//! buffer. A connection task ends only when hyper has written its answer to
//! the socket.
//!
//! The task that accepts connections ends only in a stop. If it ends before
//! one, such as by a panic, the daemon logs it and stops as for a signal, but
//! exits with code `70`. The listener goes with the task, so step 2 cannot
//! accept the connections that wait in the backlog, and the kernel resets
//! them. The connections that the task accepted live on in tasks of their
//! own, and step 4 waits for them as in any stop.
//!
//! A `SIGINT` during a stop, such as a second Ctrl-C, ends the process at
//! once. `SIGTERM` and `SIGHUP` during a stop are ignored, so a `sapling stop`
//! during a stop waits for that stop to finish.
//!
//! A daemon that dies of a second `SIGINT`, that crashes, or that gets
//! `SIGKILL` does not unlock. The kernel then releases both locks when their
//! files close, in no promised order. See the module documentation of
//! `instance_lock` and of `data_lock`.

mod access;
mod activity;
mod apps;
mod authority;
#[cfg(target_os = "linux")]
mod buses;
mod cache;
pub(crate) mod command;
mod connections;
pub(crate) mod consent;
mod creates;
mod decisions;
mod echo;
mod executor;
#[cfg(debug_assertions)]
mod fault;
mod fetch;
mod file_limit;
pub(crate) mod frames;
mod gate;
mod grace;
mod grant;
mod in_flight;
mod index;
mod join;
mod kernel;
mod keys;
mod layers;
mod lease;
mod library;
mod members;
mod names;
mod network;
mod open;
#[cfg(target_os = "linux")]
mod portal;
pub(crate) use open::WORKER_FULL;
mod peers;
mod persona;
pub(crate) mod projection;
mod propagation;
mod proposals;
mod roster;
mod selector;
mod shadow;
mod share;
mod sharing;
mod space;
mod space_peers;
mod status;
mod subscription;
mod sync;
#[cfg(test)]
pub(crate) mod testing;
mod transact;
mod workers;

use std::fs::Permissions;
use std::io;
use std::os::unix::fs::{FileTypeExt, PermissionsExt};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use axum::middleware;
use sapling_core::suffix;
use signal_hook::consts::SIGINT;
use tokio::net::UnixListener;
use tokio::signal::unix::{Signal, SignalKind, signal};
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tracing::Instrument;

use crate::cli::DaemonArgs;
use crate::data_dir::DataDir;
use crate::data_lock::{DataLock, DataLockError};
use crate::diagnostics;
use crate::dialog::{Relay, Storage, Stores};
use crate::exit::Exit;
use crate::instance_lock::{InstanceLock, LockError};
use crate::output::diagnose;
use crate::runtime_dir::RuntimeDir;
use crate::wire;

/// The mode of the socket.
const SOCKET_MODE: u32 = 0o600;

/// How long a stop lets the in-flight requests finish.
const GRACE: Duration = Duration::from_secs(5);

/// How long a stop waits for the blocking tasks of the async runtime after the
/// grace period. A blocking task that is still busy then is left behind.
const CLOSE_WAIT: Duration = Duration::from_secs(1);

/// The longest time from the start of a stop until the daemon unlocks the
/// instance lock. A client that finds the socket gone waits this long, at
/// most, before it can start a new daemon. A stop that no request holds up
/// takes milliseconds, and one with a connection that sends nothing takes
/// [`connections::FIRST_BYTE_WAIT`].
pub const LONGEST_STOP: Duration = GRACE.saturating_add(CLOSE_WAIT);

// The workers stop during the grace period, beside the connections, so they
// add nothing to the longest stop.
const _: () = assert!(
    workers::SHUTDOWN_DEADLINE.as_millis() < GRACE.as_millis(),
    "the workers stop within the grace period"
);

/// The mode of a daemon. See PDD001, "Two Modes".
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    /// Started by a person. Logs to standard error, and runs until a signal.
    Foreground,
    /// Started by a client with auto-start. Exits when idle.
    ExitWhenIdle,
}

impl Mode {
    /// The name of the mode in `status`.
    fn as_str(self) -> &'static str {
        match self {
            Self::Foreground => "foreground",
            Self::ExitWhenIdle => "exit-when-idle",
        }
    }
}

impl From<&DaemonArgs> for Mode {
    fn from(args: &DaemonArgs) -> Self {
        if args.exit_when_idle {
            Self::ExitWhenIdle
        } else {
            Self::Foreground
        }
    }
}

/// Keeps every file that the daemon creates private to the user. The daemon
/// calls this first, before it creates the runtime directory.
pub fn restrict_umask() {
    rustix::process::umask(rustix::fs::Mode::from_raw_mode(0o077));
}

/// The variable that keeps a daemon of a debug build dumpable, for a test
/// that reads what the kernel shows only of a dumpable process, such as its
/// open files in `/proc/<pid>/fd`. A release build reads no variable.
#[cfg(debug_assertions)]
pub const DUMPABLE_VAR: &str = "SAPLING_TEST_DUMPABLE";

/// Makes the daemon non-dumpable, before it loads any key: no process of the
/// same user can then attach to it with `ptrace`, or read its memory through
/// `/proc`, as the classic setting of Yama allows for a dumpable process. See
/// PDD007, "The Sandbox of a Worker". Each worker execs, so it does not keep
/// the setting, and holds no key of the daemon.
fn mark_not_dumpable() {
    #[cfg(debug_assertions)]
    if std::env::var_os(DUMPABLE_VAR).is_some_and(|value| !value.is_empty()) {
        return;
    }
    #[cfg(any(target_os = "linux", target_os = "android"))]
    if let Err(error) =
        rustix::process::set_dumpable_behavior(rustix::process::DumpableBehavior::NotDumpable)
    {
        diagnose!("sapling daemon: cannot make the daemon non-dumpable: {error}");
    }
}

/// Runs the daemon in `runtime_dir` until it stops, and returns its exit code.
pub fn run(runtime_dir: &RuntimeDir, args: &DaemonArgs) -> Exit {
    let started = Instant::now();
    mark_not_dumpable();
    let mode = Mode::from(args);
    // A daemon in exit-when-idle mode has no terminal. It writes to its log
    // files once it holds the instance lock.
    if mode == Mode::Foreground {
        diagnostics::init_foreground_daemon();
    }

    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            diagnose!("sapling daemon: cannot start the async runtime: {error}");
            return Exit::Internal;
        }
    };

    // The daemon catches the stop signals before it takes the lock. From the
    // moment a stop can find the daemon, a signal stops it cleanly.
    let signals = match runtime.block_on(async { StopSignals::catch() }) {
        Ok(signals) => signals,
        Err(error) => {
            diagnose!("sapling daemon: cannot catch the stop signals: {error}");
            return Exit::Internal;
        }
    };

    let lock = match InstanceLock::acquire(runtime_dir) {
        Ok(lock) => lock,
        Err(LockError::Held { pid }) => {
            // A daemon in exit-when-idle mode loses the lock as a matter of
            // course, when two clients start a daemon at the same moment.
            if mode == Mode::Foreground {
                let pid = pid.map_or_else(|| "unknown".to_owned(), |pid| pid.to_string());
                diagnose!(
                    "sapling daemon: a daemon is already running (pid {pid}, runtime dir {})",
                    runtime_dir.path().display()
                );
            }
            return Exit::AlreadyRunning;
        }
        Err(LockError::RuntimeDir(error)) => {
            diagnose!("sapling daemon: {error}");
            return Exit::Config;
        }
        Err(error) => {
            diagnose!("sapling daemon: {error}");
            return Exit::Io;
        }
    };
    let log = match mode {
        Mode::Foreground => None,
        Mode::ExitWhenIdle => match diagnostics::init_file_daemon(runtime_dir.path()) {
            Ok(log) => Some(log),
            Err(error) => {
                // The daemon serves without a log, and `status` reports none.
                diagnose!("sapling daemon: cannot open the log files: {error}");
                None
            }
        },
    };
    // Every line of the daemon carries its process id. A new daemon appends to
    // the log file of the daemon before it, so the id tells their lines apart.
    let span = tracing::info_span!("daemon", pid = std::process::id());
    let _entered = span.enter();
    tracing::info!(
        lock = %runtime_dir.lock_path().display(),
        "took the instance lock"
    );
    #[cfg(debug_assertions)]
    if let Err(error) = fault::from_env().and_then(|()| crate::fixture::from_env()) {
        diagnose!("sapling daemon: {error}");
        return Exit::Config;
    }

    // 2. A daemon that cannot use its data directory reports it as a failed
    //    start. A daemon in exit-when-idle mode has no terminal, so its log
    //    gets the error.
    let data_dir = match DataDir::for_daemon() {
        Ok(data_dir) => data_dir,
        Err(error) => {
            if mode == Mode::ExitWhenIdle {
                tracing::error!(%error, "cannot use the data directory");
            }
            diagnose!("sapling daemon: {error}");
            return Exit::Config;
        }
    };
    tracing::info!(data_dir = %data_dir.path().display(), "checked the data directory");

    // The relay of each endpoint: `--relay`, or else `SAPLING_RELAY`, or
    // none. See PDD006, "The Relay".
    let relay = match relay(args) {
        Ok(relay) => relay,
        Err(error) => {
            if mode == Mode::ExitWhenIdle {
                tracing::error!(%error, "cannot use the relay");
            }
            diagnose!("sapling daemon: {error}");
            return Exit::Config;
        }
    };

    // 3. An overlap with another daemon is a mistake in the configuration, not
    //    a lost race, so it is reported as a failed start, as step 2 is.
    let data_lock = match DataLock::acquire(&data_dir, &lock) {
        Ok(data_lock) => data_lock,
        Err(error) => {
            if mode == Mode::ExitWhenIdle {
                tracing::error!(%error, "cannot take the data lock");
            }
            diagnose!("sapling daemon: {error}");
            return match error {
                DataLockError::Held { .. } | DataLockError::DataDir(_) => Exit::Config,
                DataLockError::Open { .. }
                | DataLockError::Lock { .. }
                | DataLockError::Write { .. } => Exit::Io,
            };
        }
    };
    tracing::info!(lock = %data_dir.lock_path().display(), "took the data lock");

    // The storage opens no store until a route needs one. See PDD002, "Lazy
    // Storage". It borrows the data lock, so it closes first.
    let storage = match Storage::new(&data_dir, &data_lock) {
        Ok(storage) => storage,
        Err(error) => {
            if mode == Mode::ExitWhenIdle {
                tracing::error!(%error, "cannot prepare the storage");
            }
            diagnose!("sapling daemon: cannot prepare the storage: {error}");
            return Exit::Io;
        }
    };

    let activity = activity::Activity::default();
    // The engine of the workers, whose version and settings key the cache of
    // compiled components. The daemon compiles and runs no code with it.
    let engine = match crate::embedder::Embedder::new() {
        Ok(engine) => engine,
        Err(error) => {
            diagnose!("sapling daemon: cannot start the engine of the workers: {error:#}");
            return Exit::Internal;
        }
    };
    let network = network::Network::new(storage.stores(), relay);
    let facts = status::Facts {
        started,
        pid: std::process::id(),
        runtime_dir: runtime_dir.path().to_path_buf(),
        socket: runtime_dir.socket_path(),
        data_dir: data_dir.path().to_path_buf(),
        default_data_dir: data_dir.is_default(),
        log: log.as_ref().map(|log| log.link.clone()),
        mode,
        idle_timer: (mode == Mode::ExitWhenIdle).then_some(args.idle_timer),
        file_limit: file_limit::raise(),
        frames: frames::Frames::open(&activity, runtime_dir.path()),
        activity: activity.clone(),
        workers: workers::Workers::new(
            library::Library::from_env(),
            cache::Cache::new(data_dir.path(), &engine),
            &activity,
            &names::Names {
                stores: storage.stores(),
                turns: network.turns().clone(),
                subscriptions: network.subscriptions().clone(),
                renames: transact::Turns::default(),
            },
        ),
        network,
    };
    // A worker of the space domain reaches the replicas of peers through the
    // network of the daemon. See PDD011, "A Worker Reads a Peer".
    facts.workers.reach_through(&facts.network);
    // A worker asks the person for an access past its default in a prompt of
    // the frames of the daemon. See PDD008, "One Path for Access".
    facts.workers.ask_through(Arc::new(facts.frames.clone()));

    let sigint_ends = Arc::clone(&signals.sigint_ends);
    let served = runtime.block_on(serve(runtime_dir, signals, facts, storage.stores()));
    // The shutdown of the runtime cancels the task that waits for a second
    // `SIGINT`, and a blocking task can hold the shutdown for up to
    // `CLOSE_WAIT`. So `SIGINT` gets its default action back first, and ends
    // the process at once from here on, as a second `SIGINT` does.
    sigint_ends.store(true, Ordering::SeqCst);
    // 4, continued. Shutting down the runtime drops the tasks of the
    // connections that outlived the grace period, which closes them. The wait
    // is bounded, so a blocking task that does not finish cannot hang the stop.
    runtime.shutdown_timeout(CLOSE_WAIT);
    // 5. Close the storage. See PDD002, "One Daemon for Each Data Directory".
    //    The tasks of the runtime are gone, so no request holds a store,
    //    unless a blocking task outlived `CLOSE_WAIT`. The storage borrows the
    //    data lock, so the compiler keeps it before the release of the data
    //    lock.
    let closed = storage.close();
    let exit = stopped(served, closed);
    if !closed {
        // A task that still holds a store can still write to the data
        // directory. The locks stay held until the process exits, and the
        // kernel then releases them as for a crash, so no other daemon opens
        // the data directory while that task runs.
        std::mem::forget(data_lock);
        drop(log);
        std::mem::forget(lock);
        #[cfg(debug_assertions)]
        fault::linger();
        return exit;
    }
    // 5, continued. The locks go in the reverse of the start order. The data
    // lock goes before the instance lock, so a free instance lock means a free
    // data lock. The data lock borrows the instance lock, so the compiler
    // keeps this order.
    drop(data_lock);
    // The log is flushed before the unlock, so that the lines of the next
    // daemon follow the last line of this one.
    drop(log);
    // The instance lock goes last, so a new daemon never binds while this one
    // still serves connections. The drop unlocks the file at once.
    drop(lock);
    exit
}

/// The variable that sets the relay of each endpoint, when `--relay` does
/// not. See PDD006, "The Relay".
const RELAY_VAR: &str = "SAPLING_RELAY";

/// The relay of `args`, or of `SAPLING_RELAY`, or none. An empty variable is
/// none. A value that is not a URL is an error of the configuration.
fn relay(args: &DaemonArgs) -> Result<Option<Relay>, String> {
    let url = match &args.relay {
        Some(url) => Some(url.clone()),
        None => std::env::var(RELAY_VAR)
            .ok()
            .filter(|value| !value.is_empty()),
    };
    url.map(|url| {
        Relay::parse(&url).map_err(|error| format!("the relay {url:?} is not a URL: {error}"))
    })
    .transpose()
}

/// 5, continued. Logs the exit code of the stop, and gives it: `0`, or `70`
/// for a server that ended. `closed` is whether the storage closed. If a store
/// is still in use, the locks stay held until the process exits, and the
/// kernel releases them in no set order, as for a crash. That is an internal
/// failure, so the exit code is `70`. `served` is the exit code of
/// [`serve`], or its failure to start.
fn stopped(served: Result<Exit, Exit>, closed: bool) -> Exit {
    if !closed {
        tracing::error!(
            exit = Exit::Internal.code(),
            "daemon stopped: a store is still in use, so the locks stay held until the \
             daemon exits, and the kernel releases them in no set order"
        );
        return Exit::Internal;
    }
    match served {
        Ok(Exit::Success) => {
            tracing::info!(exit = Exit::Success.code(), "daemon stopped");
            Exit::Success
        }
        Ok(exit) => {
            tracing::error!(exit = exit.code(), "daemon stopped");
            exit
        }
        Err(exit) => exit,
    }
}

/// Deletes a socket left behind, binds a new one, and serves on it until a
/// stop signal, until the idle timer fires, or until the server ends. Then it
/// does steps 1 to 4 of the stop, and returns the exit code of the stop. The
/// caller closes the connections that remain.
///
/// On a failure to start, it returns the exit code as an error. A socket that
/// it bound then stays, and the next daemon deletes it.
async fn serve(
    runtime_dir: &RuntimeDir,
    signals: StopSignals,
    facts: status::Facts,
    stores: Stores,
) -> Result<Exit, Exit> {
    let socket = runtime_dir.socket_path();
    let listener = match bind(&socket) {
        Ok(listener) => listener,
        Err(error) => {
            // A daemon in exit-when-idle mode has no terminal, so its log gets
            // the error.
            if facts.mode == Mode::ExitWhenIdle {
                tracing::error!(socket = %socket.display(), %error, "cannot bind the socket");
            }
            diagnose!("sapling daemon: cannot bind {}: {error}", socket.display());
            return Err(Exit::Io);
        }
    };
    // A remembered approval of storage holds across a restart, before any
    // write. See PDD010, "A Remembered Decision".
    decisions::restore_ceilings(&stores).await;
    tracing::info!(
        socket = %socket.display(),
        mode = facts.mode.as_str(),
        idle_timer = ?facts.idle_timer,
        "daemon ready"
    );

    // The installs of the data directory, on the desktop. See PDD016, "The
    // Projection".
    if let Some(projection) = projection::Projection::of_daemon(
        &facts.data_dir,
        &facts.runtime_dir,
        facts.default_data_dir,
    ) {
        tokio::spawn(projection.run(stores.clone()));
    }

    // Setting `stopping` to true tells the server to stop accepting
    // connections, and each connection to close once its request is done.
    // Each connection holds a receiver until it closes, so the stop can wait
    // for them.
    let (stopping, stopped) = watch::channel(false);
    let activity = facts.activity.clone();
    let network = facts.network.clone();
    let workers = facts.workers.clone();
    let leases = lease::Leases::new(activity.clone());
    let subscriptions = network.subscriptions().clone();
    // Only a daemon in exit-when-idle mode has an idle timer.
    let idle_timer = facts.idle_timer;
    let mut server = tokio::spawn(
        connections::serve(
            listener,
            app(facts, &leases, &subscriptions, stores),
            activity.clone(),
            stopped,
        )
        .in_current_span(),
    );

    // Each persona that holds a shared space syncs from the start. Sync holds
    // no daemon alive: it runs beside the idle timer, and counts as no
    // activity. See PDD006, "When Sync Runs".
    network.begin();

    // The daemon is ready, so the idle timer can start. The server serves
    // until the stop, so a server that ends first has failed. A daemon that
    // accepts no connection would only hold the lock and the socket, so it
    // stops too.
    let idle_or_failed = async {
        let idle = async {
            match idle_timer {
                Some(timer) => activity.idle_for(timer).await,
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            () = idle => Stop::Idle,
            ended = &mut server => Stop::ServerEnded(ended.err().map(|error| error.to_string())),
        }
    };
    let stop = signals.stop_or(idle_or_failed).await;
    match &stop {
        Stop::Signal(signal) => tracing::info!(signal, "shutting down"),
        Stop::Idle => tracing::info!(idle_timer = ?idle_timer, "idle; shutting down"),
        Stop::ServerEnded(error) => tracing::error!(
            error = error.as_deref().unwrap_or("it returned"),
            "the server stopped accepting connections; shutting down"
        ),
    }
    // Each worker gets `shutdown`, and is killed at its deadline, while the
    // connections finish. See PDD007, "When a Worker Stops".
    let (exit, ()) = tokio::join!(
        shut_down(stop, &socket, stopping, &leases, server),
        workers.stop_all(),
    );
    // The endpoints close after the connections of the clients, so that a
    // request in flight finishes with its endpoint.
    network.stop().await;
    Ok(exit)
}

/// The routes of the daemon, with the in-flight count around them: the
/// status, the echo, the lease, the grant and the peers of a space (see
/// [`store_routes_with`]), and the open of a domain. The routes of a persona
/// and of a space are routes of the guest kernels of their domains (PDD007,
/// "The Routes of the Daemon").
///
/// The in-flight count wraps every other layer, so it covers the whole
/// response of each request, errors included. A lease is exempt: its route
/// counts it as a lease instead.
fn app(
    facts: status::Facts,
    leases: &lease::Leases,
    subscriptions: &subscription::Subscriptions,
    stores: Stores,
) -> axum::Router {
    let activity = facts.activity.clone();
    let network = facts.network.clone();
    let turns = network.turns().clone();
    // The routes take the turn of each change of the names of a persona with
    // the effects of the commands of the workers.
    let renames = facts.workers.named().renames.clone();
    let opens = open::routes(stores.clone(), facts.workers.clone());
    let facts_frames = facts.frames.clone();
    let facts_workers = facts.workers.clone();
    let facts_data_dir = facts.data_dir.clone();
    #[cfg(debug_assertions)]
    let test_routes = workers::test_routes(facts.workers.clone())
        .merge(frames::test_routes(facts.frames.clone()));
    let routes = status::routes(Arc::new(facts))
        .merge(echo::routes())
        .merge(lease::routes(leases.clone()))
        .merge(store_routes_with(
            stores.clone(),
            &turns,
            &renames,
            subscriptions,
            &network,
        ));
    let routes = routes
        .merge(opens)
        .merge(frames::routes(facts_frames, stores.clone(), facts_workers))
        .merge(apps::routes(stores.clone(), facts_data_dir))
        .merge(decisions::routes(stores.clone()));
    #[cfg(debug_assertions)]
    let routes = routes.merge(test_routes);
    // The routes of a branch are routes of the persona and space domains
    // (PDD007, "The Routes of the Daemon"): the daemon socket answers each
    // with `404`.
    wire::router(routes).layer(middleware::from_fn_with_state(activity, in_flight::track))
}

/// The grant route, and the peers of a space, on `stores`. A grant writes
/// nothing, and takes no turn. The peers of a space write nothing either:
/// the turns of each persona in `turns`, of each change of its names in
/// `renames`, and the subscriptions, are those that a share and a join of
/// the effects take too.
fn store_routes_with(
    stores: Stores,
    turns: &transact::Turns,
    renames: &transact::Turns,
    subscriptions: &subscription::Subscriptions,
    network: &network::Network,
) -> axum::Router {
    let named = names::Names {
        stores: stores.clone(),
        turns: turns.clone(),
        subscriptions: subscriptions.clone(),
        renames: renames.clone(),
    };
    let sharing = share::Sharing {
        names: named,
        network: network.clone(),
    };
    grant::routes(stores)
        .merge(space_peers::routes(sharing.clone()))
        .merge(kernel::routes(sharing))
}

/// Does steps 1 to 4 of the stop that `stop` started, and returns its exit
/// code. The caller closes the connections that remain. A stop for a `server`
/// that ended exits with code `70`.
#[tracing::instrument(name = "stop", skip_all)]
async fn shut_down(
    stop: Stop,
    socket: &Path,
    stopping: watch::Sender<bool>,
    leases: &lease::Leases,
    server: JoinHandle<()>,
) -> Exit {
    // 1. Delete the socket, so that no new client connects to this daemon. A
    //    new client finds no socket, and starts a new daemon once the lock is
    //    free.
    remove_socket(socket);
    // 2. Accept the connections that wait already, and stop accepting. A
    //    server that ended took the listener with it, and the kernel resets
    //    the connections that waited in its backlog. Each connection closes
    //    once its request is done.
    stopping.send_replace(true);
    // 3. Send `shutting-down` to each lease holder, and close the leases.
    //    The server then closes each of their connections as its stream ends.
    //    Each worker sends `shutting-down` to its own subscribers.
    leases.close();
    // 4. Let the connections finish, for at most the grace period. The
    //    connections that remain close when the runtime shuts down.
    let ended = matches!(stop, Stop::ServerEnded(_));
    let finished = async {
        // A server that ended is done already, and its connections live on
        // in tasks of their own.
        if !ended && let Err(error) = server.await {
            tracing::warn!(%error, "the server failed while it stopped");
        }
        // The server and each connection hold a receiver of `stopping`
        // until they end. A connection ends once hyper has written its
        // answer, not when the in-flight count drops. See `in_flight`.
        stopping.closed().await;
    };
    if tokio::time::timeout(GRACE, finished).await.is_err() {
        tracing::warn!(
            grace = ?GRACE,
            "closing the connections that did not finish in the grace period"
        );
    }
    if ended { Exit::Internal } else { Exit::Success }
}

/// The signals that stop the daemon: `SIGINT`, `SIGTERM`, and `SIGHUP`.
///
/// While they are caught, none of them ends the process by its default action.
/// The first starts a stop, unless the idle timer started one first. A
/// `SIGINT` during a stop ends the process at once. `SIGTERM` and `SIGHUP`
/// during a stop are ignored.
struct StopSignals {
    interrupt: Signal,
    terminate: Signal,
    hangup: Signal,
    /// Once set, a `SIGINT` ends the process by its default action, in the
    /// signal handler itself, whatever the runtime is doing.
    sigint_ends: Arc<AtomicBool>,
}

impl StopSignals {
    /// Catches the stop signals from now on. A signal that arrives before the
    /// daemon waits for it is kept, and not lost.
    fn catch() -> io::Result<Self> {
        let sigint_ends = Arc::new(AtomicBool::new(false));
        signal_hook::flag::register_conditional_default(SIGINT, Arc::clone(&sigint_ends))?;
        Ok(Self {
            interrupt: signal(SignalKind::interrupt())?,
            terminate: signal(SignalKind::terminate())?,
            hangup: signal(SignalKind::hangup())?,
            sigint_ends,
        })
    }

    /// Waits for the first stop signal or for `other` to complete, and returns
    /// which came first. From then on, a `SIGINT` ends the process at once.
    ///
    /// A person presses Ctrl-C again to stop at once. A `SIGTERM` comes from
    /// `sapling stop` or a service manager, which waits for the lock to be
    /// free. So the stop that is in progress runs to completion.
    async fn stop_or(mut self, other: impl Future<Output = Stop>) -> Stop {
        let first = tokio::select! {
            _ = self.interrupt.recv() => Stop::Signal("SIGINT"),
            _ = self.terminate.recv() => Stop::Signal("SIGTERM"),
            _ = self.hangup.recv() => Stop::Signal("SIGHUP"),
            stop = other => stop,
        };
        tokio::spawn(
            async move {
                loop {
                    let signal = tokio::select! {
                        _ = self.interrupt.recv() => break,
                        _ = self.terminate.recv() => "SIGTERM",
                        _ = self.hangup.recv() => "SIGHUP",
                    };
                    tracing::info!(signal, "already shutting down; ignoring the signal");
                }
                tracing::warn!(signal = "SIGINT", "second stop signal; exiting at once");
                die_of(SIGINT);
            }
            .in_current_span(),
        );
        first
    }
}

/// What started a stop.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Stop {
    /// A stop signal, by name.
    Signal(&'static str),
    /// The idle timer of a daemon in exit-when-idle mode fired.
    Idle,
    /// The server ended before the stop, with its panic, if it panicked.
    ServerEnded(Option<String>),
}

/// Ends the process at once by the default action of `signal`, as if the
/// signal were not caught. The next daemon deletes the socket left behind.
fn die_of(signal: std::ffi::c_int) -> ! {
    // This restores the default action, unblocks the signal, and raises it.
    let _ = signal_hook::low_level::emulate_default_handler(signal);
    // The raise returns only if the signal has no default action that ends
    // the process, which no stop signal lacks.
    std::process::exit(128 + signal);
}

/// Binds the socket at `path` with mode `0600`.
///
/// The caller holds the instance lock, so a socket file at `path` belongs to
/// a daemon that crashed, and no daemon listens on it. Anything else at `path`
/// is not the daemon's to delete, and the bind fails.
fn bind(path: &Path) -> io::Result<UnixListener> {
    match std::fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_socket() => {
            std::fs::remove_file(path)?;
            tracing::info!(socket = %path.display(), "deleted a socket left behind");
        }
        Ok(_) => {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "a file that is not a socket is in its place",
            ));
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    let listener = UnixListener::bind(path)?;
    std::fs::set_permissions(path, Permissions::from_mode(SOCKET_MODE))?;
    Ok(listener)
}

/// Deletes the socket at `path` as the daemon stops. The daemon holds the
/// instance lock, so a socket at `path` is its own.
fn remove_socket(path: &Path) {
    let is_socket =
        std::fs::symlink_metadata(path).is_ok_and(|metadata| metadata.file_type().is_socket());
    if !is_socket {
        tracing::warn!(socket = %path.display(), "the socket is gone or replaced; leaving it");
        return;
    }
    match std::fs::remove_file(path) {
        Ok(()) => tracing::info!(socket = %path.display(), "deleted the socket"),
        Err(error) => {
            tracing::warn!(socket = %path.display(), %error, "cannot delete the socket");
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::os::unix::net;

    use super::*;

    /// A stop whose server ended, with a socket to delete and the parts that
    /// the server shared, as [`serve`] has them when the server dies.
    struct Ended {
        _dir: tempfile::TempDir,
        socket: std::path::PathBuf,
        stopping: watch::Sender<bool>,
        leases: lease::Leases,
        server: JoinHandle<()>,
        stop: Stop,
    }

    /// A server that dies of a panic, as the task that accepts connections
    /// would if it had a bug. It started no connection.
    async fn ended() -> Ended {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("s.sock");
        let _listener = bind(&socket).unwrap();
        let leases = lease::Leases::new(activity::Activity::default());
        let (stopping, _) = watch::channel(false);
        let mut server = tokio::spawn(async { panic!("the accept task dies") });
        let error = (&mut server).await.unwrap_err();
        Ended {
            _dir: dir,
            socket,
            stopping,
            leases,
            server,
            stop: Stop::ServerEnded(Some(error.to_string())),
        }
    }

    /// PDD002, "Sessions": the effects of `create-persona` and `create-space`
    /// take one turn, so a persona create and a space create do not run at
    /// once. While the turn is held, neither starts; once it is free, both
    /// run.
    #[tokio::test]
    async fn it_gives_persona_creates_and_space_creates_one_turn() {
        let private = || {
            let dir = tempfile::tempdir().unwrap();
            std::fs::set_permissions(dir.path(), Permissions::from_mode(0o700)).unwrap();
            dir
        };
        let (runtime, data) = (private(), private());
        let instance = InstanceLock::acquire(&RuntimeDir::at(runtime.path())).unwrap();
        let data_dir = DataDir::at(data.path());
        let data_lock = DataLock::acquire(&data_dir, &instance).unwrap();
        let storage = Storage::new(&data_dir, &data_lock).unwrap();
        let creates = creates::Creates::default();
        let effects = executor::Providers::new(names::Names::of(storage.stores()), creates.clone());
        let ana = testing::create_persona(&effects, "ana").await;

        let turn = creates.one().await;
        let persona = tokio::spawn({
            let effects = effects.clone();
            async move { testing::create_persona(&effects, "work").await }
        });
        let space = tokio::spawn({
            let effects = effects.clone();
            async move { testing::try_create_space(&effects, &ana, "x").await }
        });
        tokio::time::sleep(Duration::from_millis(300)).await;
        let waited = (!persona.is_finished(), !space.is_finished());
        drop(turn);

        assert_eq!(waited, (true, true), "each create must wait for the turn");
        assert_eq!(persona.await.unwrap().name, "work");
        space.await.unwrap().unwrap();
        drop(effects);
        assert!(storage.close());
    }

    /// Step 5: a store still in use at the stop keeps the locks held, so the
    /// kernel releases them in no set order. The stop exits with `70`, and
    /// logs why.
    #[test]
    fn it_exits_with_70_and_says_why_when_a_store_is_still_in_use() {
        use std::sync::Mutex;

        /// A writer that keeps what it gets.
        #[derive(Clone, Default)]
        struct Log(Arc<Mutex<Vec<u8>>>);

        impl Write for Log {
            fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(bytes);
                Ok(bytes.len())
            }

            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }

        let cases = [
            (Ok(Exit::Success), true, Exit::Success, "exit=0"),
            (Ok(Exit::Internal), true, Exit::Internal, "exit=70"),
            (
                Ok(Exit::Success),
                false,
                Exit::Internal,
                "a store is still in use",
            ),
            (
                Ok(Exit::Internal),
                false,
                Exit::Internal,
                "a store is still in use",
            ),
        ];
        for (served, closed, expected, line) in cases {
            let log = Log::default();
            let subscriber = tracing_subscriber::fmt()
                .with_writer({
                    let log = log.clone();
                    move || log.clone()
                })
                .with_ansi(false)
                .finish();

            let exit = tracing::subscriber::with_default(subscriber, || stopped(served, closed));

            let log = String::from_utf8(log.0.lock().unwrap().clone()).unwrap();
            assert_eq!(exit, expected, "closed={closed}: {log}");
            assert!(log.contains("daemon stopped"), "{log}");
            assert!(log.contains(line), "{log}");
            assert!(log.contains(&format!("exit={}", expected.code())), "{log}");
        }
    }

    #[tokio::test]
    async fn it_stops_as_for_a_signal_when_the_server_ends_but_exits_with_70() {
        let Ended {
            _dir,
            socket,
            stopping,
            leases,
            server,
            stop,
        } = ended().await;

        let exit = shut_down(stop, &socket, stopping, &leases, server).await;

        assert_eq!(exit, Exit::Internal);
        assert!(!socket.exists(), "the stop should delete the socket");
    }

    /// Step 4: the connections that the server accepted outlive it, so the
    /// stop waits for them, for at most the grace period.
    #[tokio::test]
    async fn it_waits_for_the_connections_when_the_server_ends() {
        const CONNECTION: Duration = Duration::from_millis(300);
        let Ended {
            _dir,
            socket,
            stopping,
            leases,
            server,
            stop,
        } = ended().await;
        // A connection holds a receiver of `stopping` until it closes.
        let connection = stopping.subscribe();
        tokio::spawn(async move {
            tokio::time::sleep(CONNECTION).await;
            drop(connection);
        });
        let started = Instant::now();

        let exit = shut_down(stop, &socket, stopping, &leases, server).await;

        let waited = started.elapsed();
        assert_eq!(exit, Exit::Internal);
        assert!(waited >= CONNECTION, "{waited:?}");
        assert!(waited < GRACE, "{waited:?}");
    }

    /// Step 4 waits for the connections, and not for the in-flight count. The
    /// count drops once hyper takes the last part of an answer, and hyper can
    /// still hold the end of it in its write buffer. The shutdown of the
    /// runtime after the stop then cuts that end off.
    #[test]
    fn it_sends_the_whole_answer_to_a_slow_reader_when_the_server_ends() {
        // More than the socket takes, so that hyper holds the end of the
        // answer, and less than the socket and hyper take together.
        const SIZE: usize = 300_000;
        // How long the client waits after the stop begins before it reads.
        const LATE: Duration = Duration::from_millis(300);
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("s.sock");
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let network = network::Network::new(Stores::closed(), None);
        let facts = status::Facts {
            started: Instant::now(),
            pid: std::process::id(),
            runtime_dir: dir.path().to_path_buf(),
            socket: socket.clone(),
            data_dir: dir.path().join("data"),
            default_data_dir: false,
            log: None,
            mode: Mode::Foreground,
            idle_timer: None,
            file_limit: 1024,
            frames: frames::Frames::default(),
            activity: activity::Activity::default(),
            workers: workers::Workers::new(
                library::Library::default(),
                cache::Cache::new(dir.path(), &crate::embedder::Embedder::new().unwrap()),
                &activity::Activity::default(),
                &names::Names::of(Stores::closed()),
            ),
            network,
        };
        let activity = facts.activity.clone();
        let leases = lease::Leases::new(activity.clone());
        let subscriptions = subscription::Subscriptions::default();
        let (stopping, stopped) = watch::channel(false);
        let mut server = {
            let _runtime = runtime.enter();
            let listener = bind(&socket).unwrap();
            let app = app(facts, &leases, &subscriptions, Stores::closed());
            tokio::spawn(connections::serve(listener, app, activity.clone(), stopped))
        };
        let body: Vec<u8> = (0..SIZE).map(|i| (i % 251) as u8).collect();
        let mut client = net::UnixStream::connect(&socket).unwrap();
        let mut writer = client.try_clone().unwrap();
        let request = body.clone();
        let writer = std::thread::spawn(move || {
            write!(
                writer,
                "POST /api/sapling/echo HTTP/1.1\r\nHost: sapling\r\nContent-Length: {SIZE}\r\n\r\n"
            )
            .unwrap();
            writer.write_all(&request).unwrap();
        });
        let head = read_head(&mut client);
        assert!(head.starts_with("HTTP/1.1 200"), "{head}");
        writer.join().unwrap();
        // The client reads no more. Wait until hyper has taken the whole
        // answer, so that the count drops while the end is unsent.
        let deadline = Instant::now() + GRACE;
        while activity.load().in_flight > 0 {
            assert!(Instant::now() < deadline, "hyper should take the answer");
            std::thread::sleep(Duration::from_millis(10));
        }
        // The task that accepts connections dies.
        server.abort();
        let error = runtime.block_on(&mut server).unwrap_err();
        let stop = Stop::ServerEnded(Some(error.to_string()));
        let reader = std::thread::spawn(move || {
            std::thread::sleep(LATE);
            let mut answer = Vec::new();
            client.read_to_end(&mut answer).map(|_| answer)
        });

        let exit = runtime.block_on(shut_down(stop, &socket, stopping, &leases, server));
        // As `run` does after the stop.
        runtime.shutdown_timeout(CLOSE_WAIT);

        let answer = reader.join().unwrap().unwrap();
        assert_eq!(exit, Exit::Internal);
        assert_eq!(answer.len(), SIZE, "the client should get the whole answer");
        assert!(answer == body, "the answer should be the request body");
    }

    /// Reads the head of a response from `stream`, and no byte of its body.
    fn read_head(stream: &mut net::UnixStream) -> String {
        let mut head = Vec::new();
        let mut byte = [0];
        while !head.ends_with(b"\r\n\r\n") {
            stream.read_exact(&mut byte).unwrap();
            head.push(byte[0]);
        }
        String::from_utf8(head).unwrap()
    }
}
