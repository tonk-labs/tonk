//! The instance lock: at most one daemon for each runtime directory. See
//! PDD001, "One Daemon at a Time".
//!
//! The lock is an exclusive `flock` on `sapling.lock`. The daemon unlocks it
//! when [`InstanceLock`] drops, which is the last step of a graceful stop. If
//! the daemon exits in a different way, the kernel releases the lock when the
//! open file closes. So a stale lock cannot exist. The lock file itself stays
//! on disk. A `flock` belongs to an open file, not to a path, so a daemon that
//! deleted the file would let the next daemon lock a new file while an old
//! process still holds a lock on the deleted one.
//!
//! The lock file holds the process id of the daemon, for diagnostics and for
//! `sapling stop`. That process id can be stale. A new holder takes the lock
//! before it writes its process id, and a holder can exit right after a reader
//! sees the lock held. So a reader never trusts the process id alone. It
//! confirms that the process holds the lock. See [`Holder`].
//!
//! After an abnormal exit, the lock can outlive the daemon for a short time. A
//! daemon that dies of a second `SIGINT`, that crashes, or that gets `SIGKILL`
//! does not unlock. The kernel then releases the lock when the last copy of the
//! open file closes. From its fork to its exec, a child process has a copy of
//! each file descriptor of its parent, also one with `O_CLOEXEC`, and so of the
//! open file that holds the lock. If the daemon dies while a child that it
//! spawns is in that window, the lock stays held until the child execs or
//! exits. The daemon spawns no process yet. When it does, a client in that
//! window sees these effects:
//!
//! - `sapling stop` waits until the lock is free, which is correct.
//! - A new daemon exits with code `75`, as if another daemon ran.
//! - A new holder is not confirmed, because the lock file names the daemon
//!   that exited, not the child. `sapling stop` then exits with code `70` if
//!   the child does not exec within [`HOLDER_WAIT`].
//!
//! A `std::process::Command` child execs at once, so the window is short. A
//! child that the daemon forks and that does not exec, or that runs a slow
//! `pre_exec`, makes the window long.
//!
//! A client does not cause this. [`LockFile::is_held`] unlocks the open file
//! after its test, which releases the shared lock also for a copy in a child.
//! `O_CLOEXEC` alone does not make this safe, because it closes the copy only
//! at the exec.

use std::fmt;
use std::fs::{File, TryLockError};
use std::io::{self, Seek, SeekFrom, Write};
use std::os::fd::OwnedFd;
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use rustix::fs::{Mode, OFlags};
#[cfg(target_os = "linux")]
use rustix::process::PidfdFlags;
use rustix::process::{Pid, Signal};

use crate::runtime_dir::{LOCK_FILE, RuntimeDir, RuntimeDirError};

/// The mode of a new lock file.
const MODE: Mode = Mode::from_raw_mode(0o600);

/// How long a reader waits for the holder of the lock to be confirmed. The
/// holder writes its process id right after it takes the lock.
pub const HOLDER_WAIT: Duration = Duration::from_millis(500);

/// How many times [`Holder::confirm`] reads `/proc/locks` before it accepts
/// that a lock is not there. See [`seen_in_proc_locks`].
#[cfg(target_os = "linux")]
const PROC_LOCKS_READS: usize = 8;

/// The instance lock of a runtime directory. The daemon holds it for its whole
/// life. Dropping it releases the lock, and keeps the lock file.
#[derive(Debug)]
pub struct InstanceLock {
    file: File,
    runtime_dir: PathBuf,
}

impl InstanceLock {
    /// Takes the instance lock without a wait, and writes the process id of
    /// this process into the lock file.
    ///
    /// The lock file is opened relative to the runtime directory that
    /// [`RuntimeDir::open`] opened and checked, and never through a symbolic
    /// link.
    pub fn acquire(runtime_dir: &RuntimeDir) -> Result<Self, LockError> {
        let dir = runtime_dir.open()?;
        let path = runtime_dir.lock_path();
        let flags = OFlags::RDWR | OFlags::CREATE | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        let file = open_lock_file(&dir, flags).map_err(|source| LockError::Open {
            path: path.clone(),
            source,
        })?;

        match file.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => {
                return Err(LockError::Held {
                    pid: wait_for_holder(&file).map(|holder| holder.pid()),
                });
            }
            Err(TryLockError::Error(source)) => return Err(LockError::Lock { path, source }),
        }

        // If the write fails, `lock` drops, and so unlocks the file.
        let mut lock = Self {
            file,
            runtime_dir: runtime_dir.path().to_path_buf(),
        };
        write_pid(&mut lock.file, std::process::id())
            .map_err(|source| LockError::WritePid { path, source })?;
        Ok(lock)
    }

    /// The runtime directory that this lock belongs to.
    pub fn runtime_dir(&self) -> &Path {
        &self.runtime_dir
    }
}

/// The lock file as a client sees it. A client opens it for reading only, and
/// never creates it. `sapling stop` uses it to find the daemon.
#[derive(Debug)]
pub struct LockFile {
    file: File,
}

impl LockFile {
    /// Opens the lock file of `runtime_dir` for reading. Returns `None` if the
    /// runtime directory or the lock file does not exist. Nothing is created.
    pub fn open(runtime_dir: &RuntimeDir) -> Result<Option<Self>, LockError> {
        let dir = match runtime_dir.open() {
            Ok(dir) => dir,
            Err(RuntimeDirError::Inspect { source, .. })
                if source.kind() == io::ErrorKind::NotFound =>
            {
                return Ok(None);
            }
            Err(error) => return Err(error.into()),
        };
        let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        match open_lock_file(&dir, flags) {
            Ok(file) => Ok(Some(Self { file })),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(source) => Err(LockError::Open {
                path: runtime_dir.lock_path(),
                source,
            }),
        }
    }

    /// Whether a process holds the instance lock. This takes a shared lock
    /// without a wait, and releases it at once.
    ///
    /// The shared lock can briefly block a daemon that starts at the same
    /// moment. That daemon exits with code `75`, as if it lost to another.
    pub fn is_held(&self) -> io::Result<bool> {
        match self.file.try_lock_shared() {
            Ok(()) => {
                self.file.unlock()?;
                Ok(false)
            }
            Err(TryLockError::WouldBlock) => Ok(true),
            Err(TryLockError::Error(error)) => Err(error),
        }
    }

    /// The process that holds the instance lock, if the process id in the lock
    /// file is confirmed to hold it. This makes one attempt, with no wait.
    pub fn holder(&self) -> Option<Holder> {
        holder(&self.file)
    }
}

/// Opens `sapling.lock` in `dir` with `flags`. The flags include `O_NOFOLLOW`,
/// so the open fails on a symbolic link.
fn open_lock_file(dir: &OwnedFd, flags: OFlags) -> io::Result<File> {
    Ok(rustix::fs::openat(dir, LOCK_FILE, flags, MODE)?.into())
}

impl Drop for InstanceLock {
    /// Unlocks the file before it closes. A `flock` belongs to the open file,
    /// and a child that this process spawns shares that open file until its
    /// `exec` closes it. The close alone would leave the lock held until then.
    ///
    /// A daemon that gives its lock to a child, by a fork to daemonize or by a
    /// re-exec to upgrade, must not run this unlock in the parent.
    fn drop(&mut self) {
        let _ = self.file.unlock();
    }
}

/// Replaces the contents of the lock file with `pid`.
fn write_pid(file: &mut File, pid: u32) -> io::Result<()> {
    file.set_len(0)?;
    file.seek(SeekFrom::Start(0))?;
    writeln!(file, "{pid}")?;
    file.flush()
}

/// Waits up to [`HOLDER_WAIT`] for the process that holds the lock on `file`
/// to be confirmed. The holder can be between taking the lock and writing its
/// process id, and until it writes, the file holds nothing or a stale id.
fn wait_for_holder(file: &File) -> Option<Holder> {
    let deadline = Instant::now() + HOLDER_WAIT;
    loop {
        let holder = holder(file);
        if holder.is_some() || Instant::now() > deadline {
            return holder;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Reads the process id in the lock file, and confirms that the process holds
/// the lock. `file` is any open file of the lock file.
fn holder(file: &File) -> Option<Holder> {
    Holder::confirm(read_pid(file)?, file)
}

/// Reads the process id in the lock file, if it holds one.
fn read_pid(file: &File) -> Option<u32> {
    // The lock file holds one process id and a newline.
    let mut buffer = [0; 32];
    let read = file.read_at(&mut buffer, 0).ok()?;
    std::str::from_utf8(&buffer[..read])
        .ok()?
        .trim()
        .parse()
        .ok()
}

/// A process that holds the instance lock or the data lock, and so is a daemon.
#[derive(Debug)]
pub struct Holder {
    pid: u32,
    /// A handle to the process. It refers to this process even after the
    /// process exits and another process reuses its id.
    #[cfg(target_os = "linux")]
    pidfd: OwnedFd,
}

impl Holder {
    /// The process id of the daemon.
    pub fn pid(&self) -> u32 {
        self.pid
    }

    /// Confirms that process `pid` holds the exclusive lock on the file that
    /// `file` is open on. It has two callers:
    ///
    /// - The instance lock, for `sapling stop`, which signals only a confirmed
    ///   holder.
    /// - The data lock, which names the daemon that holds it in an overlap
    ///   message only if the holder is confirmed. See `data_lock`.
    ///
    /// The process is pinned with a pidfd first. Then the kernel says which
    /// process holds each lock, in `/proc/locks`: the file, by the name that
    /// the kernel gives it there (see [`kernel_name`]), and the process. A
    /// shared lock of a client does not count. So a stale process id, of a
    /// daemon that exited or of an unrelated process that reused the id, is
    /// never confirmed. One read of `/proc/locks` can leave out a lock that is
    /// held, so this can read it more than once. See [`seen_in_proc_locks`].
    ///
    /// `/proc/locks` is readable whether the holder is dumpable or not, and a
    /// daemon makes itself non-dumpable (see PDD007, "The Sandbox of a
    /// Worker"), which hides its `/proc/<pid>/fd` from the same user.
    #[cfg(target_os = "linux")]
    pub(crate) fn confirm(pid: u32, file: &File) -> Option<Self> {
        let pidfd = pidfd_open(pid).ok()?;
        let name = kernel_name(file)?;
        let read = || std::fs::read_to_string("/proc/locks");
        seen_in_proc_locks(read, pid, &name).then_some(Self { pid, pidfd })
    }

    /// Without `/proc` and pidfds, this trusts the process id in the lock file
    /// and confirms nothing. The id can be stale: a new holder writes its id
    /// only after it takes the lock, and a holder can exit before the read.
    /// So on these systems `sapling stop` can signal a process that does not
    /// hold the lock, and an overlap on the data directory can name a daemon
    /// that does not hold the data lock.
    #[cfg(not(target_os = "linux"))]
    pub(crate) fn confirm(pid: u32, _file: &File) -> Option<Self> {
        Some(Self { pid })
    }

    /// Sends `SIGTERM` to the daemon. On Linux the signal goes through the
    /// pidfd, so it cannot reach a process that reused the id.
    pub fn terminate(&self) -> io::Result<()> {
        #[cfg(target_os = "linux")]
        rustix::process::pidfd_send_signal(&self.pidfd, Signal::TERM)?;
        #[cfg(not(target_os = "linux"))]
        rustix::process::kill_process(pid(self.pid)?, Signal::TERM)?;
        Ok(())
    }
}

/// Opens a pidfd for process `pid`.
#[cfg(target_os = "linux")]
fn pidfd_open(pid: u32) -> io::Result<OwnedFd> {
    Ok(rustix::process::pidfd_open(
        self::pid(pid)?,
        PidfdFlags::empty(),
    )?)
}

/// Process id `pid` as a [`Pid`]. An id of `0` or above `i32::MAX` names no
/// single process.
fn pid(pid: u32) -> io::Result<Pid> {
    i32::try_from(pid)
        .ok()
        .and_then(Pid::from_raw)
        .ok_or_else(|| io::Error::other(format!("not a process id: {pid}")))
}

/// The name that `/proc/locks` gives the file that `file` is open on, such
/// as `00:22:4467`: the device and the inode, as the kernel writes them.
///
/// It is not the device of `stat`: on btrfs, `stat` gives the device of the
/// subvolume, `00:23`, where `/proc/locks` gives `00:22` for the same file.
/// So this process takes a POSIX read lock on the file for a moment, and
/// reads the name off the line of that lock. On Linux a POSIX lock and a
/// `flock` do not touch each other, so the lock of the holder neither blocks
/// it nor sees it. `None` if the lock or the read fails.
///
/// The line comes from `/proc/self/fdinfo`, which lists only the locks of this
/// open file, and which fits in one read. So no other lock on the system can
/// hide it, as one can in `/proc/locks`. See [`seen_in_proc_locks`].
#[cfg(target_os = "linux")]
fn kernel_name(file: &File) -> Option<String> {
    use std::os::fd::AsRawFd;

    use rustix::fs::{FlockOperation, fcntl_lock};

    fcntl_lock(file, FlockOperation::NonBlockingLockShared).ok()?;
    let info = std::fs::read_to_string(format!("/proc/self/fdinfo/{}", file.as_raw_fd()));
    let _ = fcntl_lock(file, FlockOperation::Unlock);
    let me = std::process::id().to_string();
    info.ok()?.lines().find_map(|line| {
        let fields: Vec<&str> = line.split_whitespace().collect();
        match fields[..] {
            ["lock:", _, "POSIX", _, "READ", holder, name, ..] if holder == me => {
                Some(name.to_owned())
            }
            _ => None,
        }
    })
}

/// Whether some read of `/proc/locks`, through `read`, shows the exclusive
/// `flock` of process `pid` on the file that the kernel names `name` there.
///
/// One read of `/proc/locks` to its end is not a snapshot of the locks. The
/// kernel gives at most one page for each `read` call, which is some 70 locks.
/// For each call, it finds the next line again by counting from the start of
/// its list of locks. If another process releases a lock between two calls,
/// each later lock moves up by one line, and one lock goes past without being
/// shown. So a line in the text proves that the lock is held, and a line that
/// is not in the text proves nothing.
///
/// Each new read is a new chance to show the line. It needs no pause, because
/// the skip depends on what other processes release during that read, and not
/// on how long this process waits. On a host under heavy load, about 2 of 100
/// reads miss a given lock, so a miss of all [`PROC_LOCKS_READS`] reads is rare.
/// It can still happen, and then the answer is `false` for a lock that is held.
/// So `false` means that the holder is not confirmed, and a caller that can wait
/// tries again. A lock that is not held is in no read, so a stale process id
/// always gets the answer `false`, at the cost of all the reads.
#[cfg(target_os = "linux")]
fn seen_in_proc_locks(mut read: impl FnMut() -> io::Result<String>, pid: u32, name: &str) -> bool {
    (0..PROC_LOCKS_READS)
        .any(|_| read().is_ok_and(|locks| holds_exclusive_flock(&locks, pid, name)))
}

/// Whether `locks`, the text of `/proc/locks`, has an exclusive `flock` of
/// process `pid` on the file that the kernel names `name` there. The kernel
/// writes one line for each lock, such as
/// `1: FLOCK  ADVISORY  WRITE 41237 00:1e:4467 0 EOF`, with the major and the
/// minor number of the device in hex, and the inode. A waiter for a lock has
/// `->` after the number of the line, and holds nothing.
#[cfg(target_os = "linux")]
fn holds_exclusive_flock(locks: &str, pid: u32, name: &str) -> bool {
    let pid = pid.to_string();
    locks.lines().any(|line| {
        let fields: Vec<&str> = line.split_whitespace().collect();
        matches!(
            fields[..],
            [_, "FLOCK", _, "WRITE", holder, held, ..] if holder == pid && held == name
        )
    })
}

/// The instance lock could not be taken.
#[derive(Debug)]
pub enum LockError {
    /// Another daemon holds the lock. The process id is the one in the lock
    /// file, if that process was confirmed to hold the lock.
    Held { pid: Option<u32> },
    /// The runtime directory failed its check when it was opened.
    RuntimeDir(RuntimeDirError),
    /// The lock file could not be opened or created.
    Open { path: PathBuf, source: io::Error },
    /// The lock could not be taken for a reason other than another holder.
    Lock { path: PathBuf, source: io::Error },
    /// The process id could not be written into the lock file.
    WritePid { path: PathBuf, source: io::Error },
}

impl From<RuntimeDirError> for LockError {
    fn from(error: RuntimeDirError) -> Self {
        Self::RuntimeDir(error)
    }
}

impl fmt::Display for LockError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Held { pid: Some(pid) } => write!(f, "another daemon (pid {pid}) holds the lock"),
            Self::Held { pid: None } => write!(f, "another daemon holds the lock"),
            Self::RuntimeDir(error) => error.fmt(f),
            Self::Open { path, source } => {
                write!(f, "cannot open the lock file {}: {source}", path.display())
            }
            Self::Lock { path, source } => {
                write!(f, "cannot lock the lock file {}: {source}", path.display())
            }
            Self::WritePid { path, source } => write!(
                f,
                "cannot write the process id into the lock file {}: {source}",
                path.display()
            ),
        }
    }
}

impl std::error::Error for LockError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Held { .. } => None,
            Self::RuntimeDir(error) => Some(error),
            Self::Open { source, .. }
            | Self::Lock { source, .. }
            | Self::WritePid { source, .. } => Some(source),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs::File;
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;

    use super::{InstanceLock, LockError, LockFile};
    use crate::runtime_dir::{RuntimeDir, RuntimeDirError};

    #[cfg(target_os = "linux")]
    #[test]
    fn it_finds_the_exclusive_flock_of_a_process_in_proc_locks() {
        use super::holds_exclusive_flock;

        let locks = "1: POSIX  ADVISORY  WRITE 41237 00:1e:4467 0 EOF\n\
                     2: FLOCK  ADVISORY  READ  41238 00:1e:4467 0 EOF\n\
                     2: -> FLOCK  ADVISORY  WRITE 41239 00:1e:4467 0 EOF\n\
                     3: FLOCK  ADVISORY  WRITE 41240 00:1e:4467 0 EOF\n";
        assert!(holds_exclusive_flock(locks, 41240, "00:1e:4467"));
        assert!(
            !holds_exclusive_flock(locks, 41240, "00:1e:4468"),
            "another inode"
        );
        assert!(
            !holds_exclusive_flock(locks, 41240, "00:1f:4467"),
            "another device"
        );
        assert!(
            !holds_exclusive_flock(locks, 41237, "00:1e:4467"),
            "a POSIX lock"
        );
        assert!(
            !holds_exclusive_flock(locks, 41238, "00:1e:4467"),
            "a shared lock"
        );
        assert!(
            !holds_exclusive_flock(locks, 41239, "00:1e:4467"),
            "a waiter"
        );
    }

    /// A line that one read of `/proc/locks` left out does not count against
    /// the process, if a later read shows it.
    #[cfg(target_os = "linux")]
    #[test]
    fn it_finds_a_flock_that_the_first_read_of_proc_locks_leaves_out() {
        use super::seen_in_proc_locks;

        let mut reads = 0;

        let seen = seen_in_proc_locks(
            || {
                reads += 1;
                let holder = if reads == 1 { 41241 } else { 41240 };
                Ok(format!(
                    "1: FLOCK  ADVISORY  WRITE {holder} 00:1e:4467 0 EOF\n"
                ))
            },
            41240,
            "00:1e:4467",
        );

        assert!(seen);
        assert_eq!(reads, 2);
    }

    /// The number of reads has an end, so a process that does not hold the
    /// lock gets its answer.
    #[cfg(target_os = "linux")]
    #[test]
    fn it_stops_to_read_proc_locks_for_a_flock_that_is_not_there() {
        use super::seen_in_proc_locks;

        let mut reads = 0;

        let seen = seen_in_proc_locks(
            || {
                reads += 1;
                Ok("1: FLOCK  ADVISORY  READ  41240 00:1e:4467 0 EOF\n".to_owned())
            },
            41240,
            "00:1e:4467",
        );

        assert!(!seen);
        assert_eq!(reads, super::PROC_LOCKS_READS);
    }

    /// While other locks come and go on the system, a daemon that holds its
    /// lock is confirmed on each attempt. Enough locks are held for
    /// `/proc/locks` to take many `read` calls, and a release between two of
    /// those calls can hide a line from one read. See
    /// [`super::seen_in_proc_locks`].
    #[cfg(target_os = "linux")]
    #[test]
    fn it_confirms_the_holder_while_other_locks_come_and_go() {
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::time::{Duration, Instant};

        use super::Holder;

        let (_temp, dir) = runtime_dir();
        let open_all = |prefix: &str, count: usize| -> Vec<File> {
            (0..count)
                .map(|index| File::create(dir.path().join(format!("{prefix}-{index}"))).unwrap())
                .collect()
        };
        let still = open_all("still", 400);
        for file in &still {
            file.try_lock().unwrap();
        }
        let moving = open_all("moving", 100);
        let held = File::create(dir.path().join("held")).unwrap();
        held.try_lock().unwrap();
        let file = File::open(dir.path().join("held")).unwrap();
        let done = AtomicBool::new(false);

        let unconfirmed = std::thread::scope(|scope| {
            scope.spawn(|| {
                while !done.load(Ordering::Relaxed) {
                    for file in &moving {
                        file.try_lock().unwrap();
                    }
                    for file in &moving {
                        file.unlock().unwrap();
                    }
                }
            });
            let mut unconfirmed = 0;
            // A limit on the time, not on the attempts, as each attempt is
            // slow on a loaded host. A loaded host then tests less, and never
            // fails for a correct reader.
            let end = Instant::now() + Duration::from_millis(500);
            while Instant::now() < end {
                unconfirmed += usize::from(Holder::confirm(std::process::id(), &file).is_none());
            }
            done.store(true, Ordering::Relaxed);
            unconfirmed
        });

        assert_eq!(unconfirmed, 0);
    }

    /// The name of a file in `/proc/locks` is the one that the kernel gives
    /// the `flock` of a holder, on any file system, and the lookup leaves no
    /// lock behind.
    #[cfg(target_os = "linux")]
    #[test]
    fn it_names_a_file_as_proc_locks_does() {
        use std::os::fd::AsFd as _;

        let (_temp, dir) = runtime_dir();
        let path = dir.path().join("named");
        let held = std::fs::File::create(&path).unwrap();
        rustix::fs::flock(held.as_fd(), rustix::fs::FlockOperation::LockExclusive).unwrap();
        let file = std::fs::File::open(&path).unwrap();

        let name = super::kernel_name(&file).unwrap();

        let read = || std::fs::read_to_string("/proc/locks");
        assert!(
            super::seen_in_proc_locks(read, std::process::id(), &name),
            "{name}"
        );
        let locks = read().unwrap();
        let me = std::process::id().to_string();
        // Other tests of this process can hold locks of their own, so only a
        // lock on this file counts.
        assert!(
            !locks.lines().any(|line| {
                let fields: Vec<&str> = line.split_whitespace().collect();
                matches!(
                    fields[..],
                    [_, "POSIX", _, _, holder, file, ..] if holder == me && file == name
                )
            }),
            "the read lock is gone:\n{locks}"
        );
    }

    /// A private runtime directory for one test.
    fn runtime_dir() -> (tempfile::TempDir, RuntimeDir) {
        let temp = tempfile::Builder::new()
            .prefix("sapling-lock-")
            .tempdir()
            .unwrap();
        set_mode(temp.path(), 0o700);
        let dir = RuntimeDir::at(temp.path());
        (temp, dir)
    }

    fn set_mode(path: &Path, mode: u32) {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
    }

    #[test]
    fn it_writes_its_process_id_into_the_lock_file() {
        let (_temp, dir) = runtime_dir();

        let _lock = InstanceLock::acquire(&dir).unwrap();

        let contents = std::fs::read_to_string(dir.lock_path()).unwrap();
        assert_eq!(contents, format!("{}\n", std::process::id()));
        let mode = std::fs::metadata(dir.lock_path())
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    #[test]
    fn it_reports_the_process_id_of_the_holder() {
        let (_temp, dir) = runtime_dir();
        let _held = InstanceLock::acquire(&dir).unwrap();

        // A second open file description conflicts with the first, even in the
        // same process.
        let error = InstanceLock::acquire(&dir).unwrap_err();

        let LockError::Held { pid } = error else {
            panic!("expected a held lock, got {error}");
        };
        assert_eq!(pid, Some(std::process::id()));
    }

    #[test]
    fn it_reports_a_held_lock_with_no_process_id() {
        let (_temp, dir) = runtime_dir();
        let holder = File::create(dir.lock_path()).unwrap();
        holder.try_lock().unwrap();

        let error = InstanceLock::acquire(&dir).unwrap_err();

        assert!(matches!(error, LockError::Held { pid: None }), "{error}");
    }

    #[test]
    fn it_keeps_the_lock_file_when_released() {
        let (_temp, dir) = runtime_dir();

        drop(InstanceLock::acquire(&dir).unwrap());

        assert!(dir.lock_path().exists());
        let _again = InstanceLock::acquire(&dir).unwrap();
    }

    #[test]
    fn it_replaces_an_old_process_id() {
        let (_temp, dir) = runtime_dir();
        std::fs::write(dir.lock_path(), "4123799999\n").unwrap();

        let _lock = InstanceLock::acquire(&dir).unwrap();

        let contents = std::fs::read_to_string(dir.lock_path()).unwrap();
        assert_eq!(contents, format!("{}\n", std::process::id()));
    }

    #[test]
    fn it_does_not_follow_a_symbolic_link_to_the_lock_file() {
        let (temp, dir) = runtime_dir();
        let target = temp.path().join("elsewhere");
        std::os::unix::fs::symlink(&target, dir.lock_path()).unwrap();

        let error = InstanceLock::acquire(&dir).unwrap_err();

        assert!(matches!(error, LockError::Open { .. }), "{error}");
        assert!(!target.exists());
    }

    #[test]
    fn it_checks_the_open_runtime_directory() {
        let (_temp, dir) = runtime_dir();
        set_mode(dir.path(), 0o755);

        let error = InstanceLock::acquire(&dir).unwrap_err();

        set_mode(dir.path(), 0o700);
        assert!(
            matches!(
                error,
                LockError::RuntimeDir(RuntimeDirError::OpenMode { mode: 0o755, .. })
            ),
            "{error}"
        );
        assert!(!dir.lock_path().exists());
    }

    #[test]
    fn it_does_not_open_a_runtime_directory_through_a_symbolic_link() {
        let (temp, _dir) = runtime_dir();
        let link = temp.path().join("link");
        std::os::unix::fs::symlink(temp.path(), &link).unwrap();

        let error = InstanceLock::acquire(&RuntimeDir::at(&link)).unwrap_err();

        assert!(
            matches!(
                error,
                LockError::RuntimeDir(RuntimeDirError::NotADirectory { .. })
            ),
            "{error}"
        );
    }

    #[test]
    fn it_opens_no_lock_file_in_a_runtime_directory_that_does_not_exist() {
        let (temp, _dir) = runtime_dir();
        let missing = RuntimeDir::at(&temp.path().join("missing"));

        assert!(LockFile::open(&missing).unwrap().is_none());
        assert!(!missing.path().exists(), "the open must not create it");
    }

    #[test]
    fn it_opens_no_lock_file_that_does_not_exist() {
        let (_temp, dir) = runtime_dir();

        assert!(LockFile::open(&dir).unwrap().is_none());
        assert!(!dir.lock_path().exists(), "the open must not create it");
    }

    #[test]
    fn it_tests_the_lock_and_releases_its_test_at_once() {
        let (_temp, dir) = runtime_dir();
        let held = InstanceLock::acquire(&dir).unwrap();
        let lock = LockFile::open(&dir).unwrap().unwrap();

        assert!(lock.is_held().unwrap());
        drop(held);
        assert!(!lock.is_held().unwrap());
        // The test released its shared lock, so a daemon can take the lock at
        // once. A child that has a copy of the file of `lock` does not keep the
        // shared lock, because `is_held` unlocks the open file, and does not
        // only close it.
        let _again = InstanceLock::acquire(&dir).unwrap();
        assert!(lock.is_held().unwrap());
    }

    #[test]
    fn it_confirms_the_process_that_holds_the_lock() {
        let (_temp, dir) = runtime_dir();
        let _held = InstanceLock::acquire(&dir).unwrap();

        let holder = LockFile::open(&dir).unwrap().unwrap().holder();

        assert_eq!(holder.map(|holder| holder.pid()), Some(std::process::id()));
    }

    // Only Linux confirms the holder, so this test and the next run only there.
    #[cfg(target_os = "linux")]
    #[test]
    fn it_does_not_confirm_a_live_process_that_does_not_hold_the_lock() {
        let (_temp, dir) = runtime_dir();
        // A new holder has taken the lock, and the file still names another
        // process, which reused the id of a daemon that exited.
        let mut other = std::process::Command::new("sleep")
            .arg("30")
            .spawn()
            .unwrap();
        let holder = File::create(dir.lock_path()).unwrap();
        holder.try_lock().unwrap();
        std::fs::write(dir.lock_path(), format!("{}\n", other.id())).unwrap();

        let confirmed = LockFile::open(&dir).unwrap().unwrap().holder();
        let error = InstanceLock::acquire(&dir).unwrap_err();

        other.kill().unwrap();
        other.wait().unwrap();
        assert!(confirmed.is_none(), "{confirmed:?}");
        assert!(matches!(error, LockError::Held { pid: None }), "{error}");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn it_does_not_confirm_a_process_that_exited() {
        let (_temp, dir) = runtime_dir();
        let mut exited = std::process::Command::new("true").spawn().unwrap();
        exited.wait().unwrap();
        let holder = File::create(dir.lock_path()).unwrap();
        holder.try_lock().unwrap();
        std::fs::write(dir.lock_path(), format!("{}\n", exited.id())).unwrap();

        let confirmed = LockFile::open(&dir).unwrap().unwrap().holder();

        assert!(confirmed.is_none(), "{confirmed:?}");
    }
}
