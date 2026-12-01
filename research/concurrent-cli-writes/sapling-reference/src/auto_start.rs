//! Auto-start: a client that needs a daemon and finds none starts one. See
//! PDD001, "Auto-start".
//!
//! The client runs its own executable as `sapling daemon start
//! --exit-when-idle`, so on Linux the new daemon is always the same build as
//! the client. See [`executable`] for other systems. The daemon is fully
//! detached. It has its own session, no terminal, and no standard stream of the
//! client. The client does not wait for it, and it never becomes a zombie
//! process of the client.
//!
//! The daemon gets no other file descriptor of the client either. A client
//! can inherit a descriptor that is not close-on-exec, such as a pipe of a
//! shell redirection, the fd `3` of `bats`, or the jobserver of `make`. A
//! daemon that kept a pipe open would keep the reader of that pipe from its
//! end of file for as long as the daemon runs.
//!
//! The daemon gets `SIG_DFL` for `SIGCHLD`, whatever the client inherited. An
//! exec keeps a signal that is ignored ignored.
//!
//! The daemon is detached with a double fork. The child of the client starts
//! a new session, forks the daemon, and exits at once. The client reaps that
//! child only. The daemon is not a child of the client, so the kernel gives it
//! to another parent that reaps it. It is not the leader of its session, so it
//! can never get a controlling terminal.
//!
//! The client decides whether to start a daemon with [`lock_is_free`]. A held
//! instance lock means that a daemon exists, on its way up or down, so the
//! client starts none. A start is safe to repeat, because the instance lock
//! lets only one daemon win. The others exit with code `75`.
//!
//! While the instance lock is free, the client also tests the data lock with
//! [`data_lock_is_held`]. A free instance lock with a held data lock means
//! that a daemon of another runtime directory owns the data directory, or
//! that a daemon crashed and the kernel has not yet released its data lock.
//! A new daemon would exit with code `78`, so the client starts none. See
//! PDD002, "The Client Finds an Overlap".

use std::io;
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};

use crate::data_dir::DataDir;
use crate::data_lock::{DataLockError, DataLockFile, Taken};
use crate::instance_lock::{LockError, LockFile};
use crate::runtime_dir::RuntimeDir;

/// Whether no daemon holds the instance lock of `runtime_dir`. A runtime
/// directory or a lock file that does not exist has no daemon. Nothing is
/// created.
///
/// This takes a shared lock without a wait, and releases it at once.
pub fn lock_is_free(runtime_dir: &RuntimeDir) -> Result<bool, LockError> {
    match LockFile::open(runtime_dir)? {
        None => Ok(true),
        Some(lock) => match lock.is_held() {
            Ok(held) => Ok(!held),
            Err(source) => Err(LockError::Lock {
                path: runtime_dir.lock_path(),
                source,
            }),
        },
    }
}

/// The process id of the daemon that holds the instance lock of
/// `runtime_dir`, if a process is confirmed to hold it. See
/// [`LockFile::holder`].
pub fn lock_holder(runtime_dir: &RuntimeDir) -> Option<u32> {
    let lock = LockFile::open(runtime_dir).ok()??;
    lock.holder().map(|holder| holder.pid())
}

/// Whether a daemon holds the data lock of `data_dir`. A data directory or a
/// lock file that does not exist counts as a free lock. Nothing is created.
///
/// This takes a shared lock without a wait, and releases it at once, as
/// [`lock_is_free`] does. See PDD002, "The Client Finds an Overlap".
pub fn data_lock_is_held(data_dir: &DataDir) -> Result<bool, DataLockError> {
    match DataLockFile::open(data_dir)? {
        None => Ok(false),
        Some(lock) => lock.is_held().map_err(|source| DataLockError::Lock {
            path: data_dir.lock_path(),
            source,
        }),
    }
}

/// The data directory `data_dir` as taken by another daemon, with that daemon
/// if a process is confirmed to hold its data lock. See
/// [`DataLockFile::holder`].
pub fn data_dir_taken(data_dir: &DataDir) -> Taken {
    let holder = DataLockFile::open(data_dir)
        .ok()
        .flatten()
        .and_then(|lock| lock.holder());
    Taken {
        dir: data_dir.path().to_path_buf(),
        holder,
    }
}

/// Starts `sapling daemon start --exit-when-idle`, fully detached, and does
/// not wait for it. The daemon gets the environment of the client, so it
/// resolves the same runtime directory and the same log filter.
///
/// An error means that no daemon started. A daemon that starts can still exit
/// at once, as one that loses the instance lock does. The connect loop of the
/// client covers that.
pub fn start_daemon() -> io::Result<()> {
    let inherited = InheritedFds::find();
    let mut command = Command::new(executable()?);
    command
        .arg0("sapling")
        .args(["daemon", "start", "--exit-when-idle"])
        // The daemon has no terminal and writes to no stream of the client.
        // A Rust program opens `/dev/null` for a standard stream that is
        // closed, so the daemon gets `/dev/null` either way.
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        // The runtime directory is an absolute path, so the daemon needs no
        // working directory, and it keeps no file system of the client busy.
        .current_dir("/");
    // SAFETY: `detach` calls `setsid`, `fork`, `_exit`, `syscall`, `fcntl`,
    // and `sigaction`, and allocates nothing. POSIX lists `setsid`, `_exit`,
    // `fcntl`, and `sigaction` as async-signal-safe. `rustix` makes the
    // `setsid` system call directly, and `signal-hook` calls `_exit` directly.
    // The comment in `detach` covers `fork`. POSIX does not list `syscall`,
    // which is not part of POSIX. In glibc and musl it only passes its
    // arguments to the kernel and sets `errno` on failure. It takes no lock,
    // so it is safe here.
    unsafe { command.pre_exec(move || detach(&inherited)) };

    // The spawn returns once the daemon has run its `exec`, or with the error
    // of that `exec`. The daemon holds the write end of the pipe on which the
    // standard library reports it, and its `exec` closes that end.
    let mut child = command.spawn()?;
    let status = match child.wait() {
        Ok(status) => status,
        // A client that inherited `SIGCHLD` as `SIG_IGN` has no child to wait
        // for, because the kernel reaps its children at once. The spawn has
        // returned, so the exec of the daemon succeeded.
        Err(error) if error.raw_os_error() == Some(libc::ECHILD) => return Ok(()),
        Err(error) => return Err(error),
    };
    if !status.success() {
        return Err(io::Error::other(format!(
            "the process that detaches the daemon failed: {status}"
        )));
    }
    Ok(())
}

/// The executable of this process. On Linux it is `/proc/self/exe`, which is
/// the same file as that of the client even when a new build has replaced
/// the file at its path. On other systems it is the path of the executable,
/// and an upgrade that replaced the file there gives a daemon of a different
/// build.
fn executable() -> io::Result<std::path::PathBuf> {
    if cfg!(target_os = "linux") {
        Ok("/proc/self/exe".into())
    } else {
        std::env::current_exe()
    }
}

/// Runs in the child of the client, between its fork and its exec. The child
/// starts a new session and forks again. The child exits at once. Its child
/// marks the inherited file descriptors close-on-exec, resets `SIGCHLD`, and
/// goes on to exec the daemon.
fn detach(inherited: &InheritedFds) -> io::Result<()> {
    rustix::process::setsid()?;
    // SAFETY: POSIX.1-2024 does not list `fork` as async-signal-safe, because
    // it runs the `pthread_atfork` handlers. Only `_Fork` is, and the `libc`
    // crate does not bind it. The risk is a lock that another thread of the
    // client held at its fork. This process is the child of that fork, and
    // has one thread. The C library took its own locks around that fork, so
    // they are free here, and the client registers no handler of its own.
    // The child only returns to the exec.
    match unsafe { libc::fork() } {
        -1 => return Err(io::Error::last_os_error()),
        0 => {}
        // `_exit` ends the process without running any handler.
        _ => signal_hook::low_level::exit(0),
    }
    close_inherited_on_exec(inherited)?;
    // SAFETY: a zeroed `sigaction` has no flags and an empty mask, and it
    // outlives the call. The old action is not read.
    unsafe {
        let mut default: libc::sigaction = std::mem::zeroed();
        default.sa_sigaction = libc::SIG_DFL;
        if libc::sigaction(libc::SIGCHLD, &default, std::ptr::null_mut()) < 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

/// Marks each file descriptor from `3` up close-on-exec, so that the exec of
/// the daemon closes each one that the client inherited.
///
/// The descriptors are marked, not closed. The standard library reports a
/// failed exec on a pipe that must stay open until the exec.
fn close_inherited_on_exec(inherited: &InheritedFds) -> io::Result<()> {
    #[cfg(target_os = "linux")]
    {
        // SAFETY: `close_range` takes no pointers. The raw syscall works with
        // a C library that has no wrapper for it.
        let marked = unsafe {
            libc::syscall(
                libc::SYS_close_range,
                3,
                libc::c_uint::MAX,
                libc::CLOSE_RANGE_CLOEXEC,
            )
        };
        if marked == 0 {
            return Ok(());
        }
        // Linux has `close_range` from 5.9, and `CLOSE_RANGE_CLOEXEC` from
        // 5.11. An older kernel fails with `ENOSYS` or `EINVAL`. A seccomp
        // filter can fail it with any error, such as `EPERM` from an older
        // default profile of Docker or a `SystemCallFilter` of systemd. On
        // any error the descriptors are marked one by one, as `closefrom` of
        // glibc and the `subprocess` module of CPython do.
    }
    match inherited {
        InheritedFds::Listed(fds) => mark_close_on_exec(fds.iter().copied()),
        InheritedFds::Below(limit) => mark_close_on_exec(3..*limit),
    }
}

/// The file descriptors from `3` up that the child marks close-on-exec when
/// `close_range` fails. The client finds them before its fork, because the
/// child cannot read a directory, which allocates.
#[derive(Debug)]
enum InheritedFds {
    /// The descriptors that `/proc/self/fd` listed. A descriptor that another
    /// thread opens between the listing and the fork is missed, unless it is
    /// close-on-exec. The standard library opens each descriptor
    /// close-on-exec, so the client opens none that is missed.
    Listed(Vec<libc::c_int>),
    /// Each descriptor below the hard limit on open files, when the listing
    /// fails. A limit can be lowered below a descriptor that is already open,
    /// so the soft limit is no bound, and neither is a hard limit that was
    /// lowered. A descriptor above it is missed. An unlimited or unknown
    /// limit counts as 2^20, the default ceiling of Linux.
    Below(libc::c_int),
}

impl InheritedFds {
    fn find() -> Self {
        match Self::list() {
            Ok(fds) => Self::Listed(fds),
            Err(_) => Self::Below(hard_open_file_limit()),
        }
    }

    /// The descriptors from `3` up that `/proc/self/fd` lists. The list also
    /// has the descriptor of the directory itself, which is closed by the
    /// fork. The child skips a descriptor that is not open, and marks one
    /// that the client opened since, which does no harm.
    fn list() -> io::Result<Vec<libc::c_int>> {
        let mut fds = Vec::new();
        for entry in std::fs::read_dir("/proc/self/fd")? {
            let name = entry?.file_name();
            match name.to_str().map(str::parse) {
                Some(Ok(fd)) if fd >= 3 => fds.push(fd),
                Some(Ok(_)) => {}
                _ => return Err(io::Error::other(format!("not a descriptor: {name:?}"))),
            }
        }
        Ok(fds)
    }
}

/// The hard limit on open files, or 2^20 if it is unlimited or unknown.
fn hard_open_file_limit() -> libc::c_int {
    const CAP: libc::c_int = 1 << 20;
    let limit = rustix::process::getrlimit(rustix::process::Resource::Nofile);
    limit
        .maximum
        .and_then(|maximum| libc::c_int::try_from(maximum).ok())
        .map_or(CAP, |maximum| maximum.min(CAP))
}

/// Marks each open file descriptor in `fds` close-on-exec.
fn mark_close_on_exec(fds: impl IntoIterator<Item = libc::c_int>) -> io::Result<()> {
    for fd in fds {
        // SAFETY: `fcntl` with `F_GETFD` or `F_SETFD` takes no pointers. A
        // descriptor that is not open fails with `EBADF`, and is skipped.
        let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
        if flags < 0 || flags & libc::FD_CLOEXEC != 0 {
            continue;
        }
        if unsafe { libc::fcntl(fd, libc::F_SETFD, flags | libc::FD_CLOEXEC) } < 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::fs::File;

    use super::lock_is_free;
    use crate::instance_lock::InstanceLock;
    use crate::runtime_dir::RuntimeDir;

    fn runtime_dir() -> (tempfile::TempDir, RuntimeDir) {
        let temp = tempfile::Builder::new()
            .prefix("sapling-auto-start-")
            .tempdir()
            .unwrap();
        // `tempfile` leaves the mode to the umask.
        std::fs::set_permissions(
            temp.path(),
            std::os::unix::fs::PermissionsExt::from_mode(0o700),
        )
        .unwrap();
        let dir = RuntimeDir::at(temp.path());
        (temp, dir)
    }

    #[test]
    fn it_finds_the_lock_free_in_a_runtime_directory_that_does_not_exist() {
        let (temp, _dir) = runtime_dir();
        let missing = RuntimeDir::at(&temp.path().join("missing"));

        assert!(lock_is_free(&missing).unwrap());
        assert!(!missing.path().exists(), "the test must not create it");
    }

    #[test]
    fn it_finds_the_lock_free_without_a_lock_file() {
        let (_temp, dir) = runtime_dir();

        assert!(lock_is_free(&dir).unwrap());
        assert!(!dir.lock_path().exists(), "the test must not create it");
    }

    #[test]
    fn it_finds_the_lock_held_while_a_daemon_holds_it() {
        let (_temp, dir) = runtime_dir();
        let held = InstanceLock::acquire(&dir).unwrap();

        assert!(!lock_is_free(&dir).unwrap());
        drop(held);
        assert!(lock_is_free(&dir).unwrap());
        // The test released its shared lock at once.
        let _again = InstanceLock::acquire(&dir).unwrap();
    }

    #[test]
    fn it_marks_an_open_descriptor_close_on_exec_without_close_range() {
        use std::os::fd::AsRawFd;

        use rustix::io::{FdFlags, dup, fcntl_getfd};

        let file = File::open("/dev/null").unwrap();
        // A `dup` has no close-on-exec flag.
        let fd = dup(&file).unwrap();
        let is_close_on_exec = || fcntl_getfd(&fd).unwrap().contains(FdFlags::CLOEXEC);
        assert!(!is_close_on_exec());

        super::mark_close_on_exec(fd.as_raw_fd()..fd.as_raw_fd() + 1).unwrap();

        assert!(is_close_on_exec());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn it_lists_the_open_descriptors_from_3_up() {
        use std::os::fd::AsRawFd;

        let file = File::open("/dev/null").unwrap();

        let fds = super::InheritedFds::list().unwrap();

        assert!(fds.contains(&file.as_raw_fd()), "{fds:?}");
        assert!(fds.iter().all(|&fd| fd >= 3), "{fds:?}");
    }

    #[test]
    fn it_finds_the_lock_free_in_a_lock_file_that_no_one_holds() {
        let (_temp, dir) = runtime_dir();
        File::create(dir.lock_path()).unwrap();

        assert!(lock_is_free(&dir).unwrap());
    }
}
