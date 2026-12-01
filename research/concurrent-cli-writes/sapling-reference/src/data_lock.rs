//! The data lock: at most one daemon for each data directory. See PDD002, "One
//! Daemon for Each Data Directory".
//!
//! The lock is an exclusive `flock` on `data.lock` in the data directory. The
//! daemon takes it at start step 3, after the instance lock, and releases it in
//! a graceful stop before the instance lock. So a free instance lock after a
//! graceful stop means a free data lock. A [`DataLock`] borrows the
//! [`InstanceLock`] that the daemon holds, so the compiler refuses code that
//! drops the instance lock first.
//!
//! A crash releases both locks, but the kernel does not promise an order. A
//! daemon that gets the instance lock can find the data lock still held for a
//! short time by a daemon that crashed. So the daemon tries again for up to
//! [`RETRY`] before it gives up.
//!
//! As with the instance lock, the lock file stays on disk, and the kernel
//! releases a lock that outlives its daemon when the last copy of the open file
//! closes. See the module documentation of `instance_lock`.
//!
//! The lock file holds the process id and the runtime directory of the daemon,
//! for diagnostics only. No decision about ownership reads them. A reader shows
//! them only for a process that is confirmed to hold the lock. See
//! [`Holder::confirm`].
//!
//! A client tests the lock through a [`DataLockFile`], with the shared,
//! non-blocking attempt that it uses for the instance lock. See PDD002, "The
//! Client Finds an Overlap".

use std::ffi::OsStr;
use std::fmt;
use std::fs::{File, TryLockError};
use std::io::{self, Seek, SeekFrom, Write};
use std::marker::PhantomData;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use rustix::fs::{Mode, OFlags};

use crate::data_dir::{DataDir, DataDirError, LOCK_FILE};
use crate::instance_lock::{Holder, InstanceLock};

/// The mode of a new lock file.
const MODE: Mode = Mode::from_raw_mode(0o600);

/// How long the daemon tries again to take a data lock that is held.
pub const RETRY: Duration = Duration::from_secs(1);

/// The pause between two attempts to take the lock.
const RETRY_PAUSE: Duration = Duration::from_millis(10);

/// The most bytes of the lock file that a reader reads: a process id, and a
/// runtime directory whose socket path fits in 107 bytes.
const MAX_CONTENTS: usize = 256;

/// The data lock of a data directory. The daemon holds it from start step 3
/// until its graceful stop. Dropping it releases the lock, and keeps the lock
/// file.
///
/// It borrows the instance lock of the daemon, which must outlive it. So the
/// data lock is always released first.
///
/// It keeps the data directory that [`DataDir::open`] opened and checked, so
/// that storage opens its files relative to that directory (see
/// [`DataLock::dir`]).
#[derive(Debug)]
pub struct DataLock<'instance> {
    file: File,
    dir: OwnedFd,
    instance: PhantomData<&'instance InstanceLock>,
}

impl<'instance> DataLock<'instance> {
    /// Takes the data lock of `data_dir` for the daemon that holds `instance`,
    /// and writes the process id of this process and the runtime directory of
    /// `instance` into the lock file. A held lock is tried again for up to
    /// [`RETRY`].
    ///
    /// The lock file is opened relative to the data directory that
    /// [`DataDir::open`] opened and checked, and never through a symbolic link.
    pub fn acquire(
        data_dir: &DataDir,
        instance: &'instance InstanceLock,
    ) -> Result<Self, DataLockError> {
        Self::acquire_within(data_dir, instance, RETRY)
    }

    fn acquire_within(
        data_dir: &DataDir,
        instance: &'instance InstanceLock,
        retry: Duration,
    ) -> Result<Self, DataLockError> {
        let dir = data_dir.open()?;
        let path = data_dir.lock_path();
        let flags = OFlags::RDWR | OFlags::CREATE | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        let file: File = rustix::fs::openat(&dir, LOCK_FILE, flags, MODE)
            .map_err(|source| DataLockError::Open {
                path: path.clone(),
                source: source.into(),
            })?
            .into();

        let deadline = Instant::now() + retry;
        loop {
            match file.try_lock() {
                Ok(()) => break,
                Err(TryLockError::WouldBlock) if Instant::now() < deadline => {
                    std::thread::sleep(RETRY_PAUSE);
                }
                Err(TryLockError::WouldBlock) => {
                    return Err(DataLockError::Held {
                        dir: data_dir.path().to_path_buf(),
                        holder: holder(&file),
                    });
                }
                Err(TryLockError::Error(source)) => {
                    return Err(DataLockError::Lock { path, source });
                }
            }
        }

        // If the write fails, `lock` drops, and so unlocks the file.
        let mut lock = Self {
            file,
            dir,
            instance: PhantomData,
        };
        write_contents(&mut lock.file, std::process::id(), instance.runtime_dir())
            .map_err(|source| DataLockError::Write { path, source })?;
        Ok(lock)
    }

    /// The data directory, as it was opened and checked before the lock was
    /// taken. A file opened relative to it (`openat`) is in the directory that
    /// passed the check, even if the path now names another.
    pub fn dir(&self) -> BorrowedFd<'_> {
        self.dir.as_fd()
    }
}

impl Drop for DataLock<'_> {
    /// Unlocks the file before it closes, for the reason that `InstanceLock`
    /// gives.
    fn drop(&mut self) {
        let _ = self.file.unlock();
    }
}

/// The data lock file as a client sees it. A client opens it for reading only,
/// and never creates it.
#[derive(Debug)]
pub struct DataLockFile {
    file: File,
}

impl DataLockFile {
    /// Opens the lock file of `data_dir` for reading. Returns `None` if the
    /// data directory or the lock file does not exist, which counts as a free
    /// lock. Nothing is created.
    ///
    /// The lock file is opened relative to the data directory that
    /// [`DataDir::open`] opened and checked, and never through a symbolic link.
    pub fn open(data_dir: &DataDir) -> Result<Option<Self>, DataLockError> {
        let dir = match data_dir.open() {
            Ok(dir) => dir,
            Err(DataDirError::Inspect { source, .. })
                if source.kind() == io::ErrorKind::NotFound =>
            {
                return Ok(None);
            }
            Err(error) => return Err(error.into()),
        };
        let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        match rustix::fs::openat(&dir, LOCK_FILE, flags, Mode::empty()) {
            Ok(file) => Ok(Some(Self { file: file.into() })),
            Err(rustix::io::Errno::NOENT) => Ok(None),
            Err(source) => Err(DataLockError::Open {
                path: data_dir.lock_path(),
                source: source.into(),
            }),
        }
    }

    /// Whether a daemon holds the data lock. This takes a shared lock without
    /// a wait, and releases it at once.
    ///
    /// The shared lock can briefly block a daemon at start step 3, which tries
    /// again for [`RETRY`].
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

    /// The daemon that holds the data lock, if the process id in the lock file
    /// is confirmed to hold it. This makes one attempt, with no wait.
    pub fn holder(&self) -> Option<Owner> {
        holder(&self.file)
    }
}

/// Replaces the contents of the lock file with `pid` and `runtime_dir`, each
/// followed by a newline, in one write.
fn write_contents(file: &mut File, pid: u32, runtime_dir: &Path) -> io::Result<()> {
    let mut contents = format!("{pid}\n").into_bytes();
    contents.extend_from_slice(runtime_dir.as_os_str().as_bytes());
    contents.push(b'\n');
    file.set_len(0)?;
    file.seek(SeekFrom::Start(0))?;
    file.write_all(&contents)?;
    file.flush()
}

/// The daemon that holds the lock on `file`, if the process id in the lock
/// file is confirmed to hold it. This makes one attempt, with no wait.
fn holder(file: &File) -> Option<Owner> {
    let (pid, runtime_dir) = read_contents(file)?;
    let holder = Holder::confirm(pid, file)?;
    Some(Owner {
        pid: holder.pid(),
        runtime_dir,
    })
}

/// Reads the process id and the runtime directory in the lock file, if it
/// holds both. The runtime directory can contain a newline, so it is all that
/// follows the first line, less the last newline. A file with no last newline
/// is cut short, and holds neither.
fn read_contents(file: &File) -> Option<(u32, PathBuf)> {
    let mut buffer = [0; MAX_CONTENTS];
    let read = file.read_at(&mut buffer, 0).ok()?;
    let contents = buffer[..read].strip_suffix(b"\n")?;
    let newline = contents.iter().position(|&byte| byte == b'\n')?;
    let (pid, runtime_dir) = (&contents[..newline], &contents[newline + 1..]);
    let pid = std::str::from_utf8(pid).ok()?.parse().ok()?;
    if runtime_dir.is_empty() {
        return None;
    }
    Some((pid, PathBuf::from(OsStr::from_bytes(runtime_dir))))
}

/// The daemon that holds a data lock, as its lock file names it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Owner {
    pub pid: u32,
    pub runtime_dir: PathBuf,
}

/// A data directory whose data lock another daemon holds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Taken {
    /// The data directory.
    pub dir: PathBuf,
    /// The daemon that holds the lock, if the lock file names it and its
    /// process is confirmed to hold the lock.
    pub holder: Option<Owner>,
}

impl fmt::Display for Taken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "the data directory {} belongs to another daemon",
            self.dir.display()
        )?;
        if let Some(Owner { pid, runtime_dir }) = &self.holder {
            write!(f, " (pid {pid}, runtime dir {})", runtime_dir.display())?;
        }
        Ok(())
    }
}

/// The data lock could not be taken.
#[derive(Debug)]
pub enum DataLockError {
    /// Another daemon held the lock for all of [`RETRY`]. The owner is the one
    /// that the lock file names, if its process was confirmed to hold the lock.
    Held { dir: PathBuf, holder: Option<Owner> },
    /// The data directory failed its check when it was opened.
    DataDir(DataDirError),
    /// The lock file could not be opened or created.
    Open { path: PathBuf, source: io::Error },
    /// The lock could not be taken for a reason other than another holder.
    Lock { path: PathBuf, source: io::Error },
    /// The process id and the runtime directory could not be written into the
    /// lock file.
    Write { path: PathBuf, source: io::Error },
}

impl From<DataDirError> for DataLockError {
    fn from(error: DataDirError) -> Self {
        Self::DataDir(error)
    }
}

impl fmt::Display for DataLockError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Held { dir, holder } => Taken {
                dir: dir.clone(),
                holder: holder.clone(),
            }
            .fmt(f),
            Self::DataDir(error) => error.fmt(f),
            Self::Open { path, source } => {
                write!(
                    f,
                    "cannot open the data lock file {}: {source}",
                    path.display()
                )
            }
            Self::Lock { path, source } => {
                write!(
                    f,
                    "cannot lock the data lock file {}: {source}",
                    path.display()
                )
            }
            Self::Write { path, source } => write!(
                f,
                "cannot write into the data lock file {}: {source}",
                path.display()
            ),
        }
    }
}

impl std::error::Error for DataLockError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Held { .. } => None,
            Self::DataDir(error) => Some(error),
            Self::Open { source, .. } | Self::Lock { source, .. } | Self::Write { source, .. } => {
                Some(source)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs::File;
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;
    use std::time::{Duration, Instant};

    use rustix::fs::OFlags;

    use super::{DataLock, DataLockError, DataLockFile, MODE, Owner, RETRY};
    use crate::data_dir::{DataDir, DataDirError};
    use crate::instance_lock::InstanceLock;
    use crate::runtime_dir::RuntimeDir;

    /// A private directory for one test.
    fn private_dir(name: &str) -> tempfile::TempDir {
        let temp = tempfile::Builder::new()
            .prefix(&format!("sapling-data-lock-{name}-"))
            .tempdir()
            .unwrap();
        set_mode(temp.path(), 0o700);
        temp
    }

    /// A private data directory for one test.
    fn data_dir() -> (tempfile::TempDir, DataDir) {
        let temp = private_dir("data");
        let dir = DataDir::at(temp.path());
        (temp, dir)
    }

    /// The instance lock of a daemon in a private runtime directory. The
    /// directory outlives the lock.
    struct Daemon {
        lock: InstanceLock,
        _dir: tempfile::TempDir,
    }

    impl Daemon {
        fn new() -> Self {
            let dir = private_dir("runtime");
            let lock = InstanceLock::acquire(&RuntimeDir::at(dir.path())).unwrap();
            Self { lock, _dir: dir }
        }

        fn runtime_dir(&self) -> &Path {
            self.lock.runtime_dir()
        }
    }

    fn set_mode(path: &Path, mode: u32) {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
    }

    #[test]
    fn it_writes_its_process_id_and_runtime_directory_into_the_lock_file() {
        let (_temp, dir) = data_dir();
        let daemon = Daemon::new();

        let _lock = DataLock::acquire(&dir, &daemon.lock).unwrap();

        let contents = std::fs::read_to_string(dir.lock_path()).unwrap();
        let expected = format!(
            "{}\n{}\n",
            std::process::id(),
            daemon.runtime_dir().display()
        );
        assert_eq!(contents, expected);
        let mode = std::fs::metadata(dir.lock_path())
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    #[test]
    fn it_names_the_confirmed_holder_after_trying_for_one_second() {
        let (_temp, dir) = data_dir();
        let (first, second) = (Daemon::new(), Daemon::new());
        let _held = DataLock::acquire(&dir, &first.lock).unwrap();
        let started = Instant::now();

        // A second open file description conflicts with the first, even in the
        // same process.
        let error = DataLock::acquire(&dir, &second.lock).unwrap_err();

        assert!(started.elapsed() >= RETRY, "{:?}", started.elapsed());
        let DataLockError::Held { dir: named, holder } = &error else {
            panic!("expected a held lock, got {error}");
        };
        assert_eq!(named, dir.path());
        assert_eq!(
            holder.as_ref(),
            Some(&Owner {
                pid: std::process::id(),
                runtime_dir: first.runtime_dir().to_path_buf(),
            })
        );
        assert_eq!(
            error.to_string(),
            format!(
                "the data directory {} belongs to another daemon (pid {}, runtime dir {})",
                dir.path().display(),
                std::process::id(),
                first.runtime_dir().display()
            )
        );
    }

    #[test]
    fn it_takes_a_lock_that_is_released_while_it_tries_again() {
        let (_temp, dir) = data_dir();
        let holder = File::create(dir.lock_path()).unwrap();
        holder.try_lock().unwrap();
        let release = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(200));
            holder.unlock().unwrap();
        });
        let daemon = Daemon::new();

        let lock = DataLock::acquire(&dir, &daemon.lock);

        release.join().unwrap();
        assert!(lock.is_ok(), "{lock:?}");
    }

    #[test]
    fn it_names_no_holder_when_the_lock_file_names_none() {
        let (_temp, dir) = data_dir();
        let holder = File::create(dir.lock_path()).unwrap();
        holder.try_lock().unwrap();
        let daemon = Daemon::new();

        let error = DataLock::acquire_within(&dir, &daemon.lock, Duration::ZERO).unwrap_err();

        assert!(
            matches!(error, DataLockError::Held { holder: None, .. }),
            "{error}"
        );
        assert_eq!(
            error.to_string(),
            format!(
                "the data directory {} belongs to another daemon",
                dir.path().display()
            )
        );
    }

    // Only Linux confirms the holder.
    #[cfg(target_os = "linux")]
    #[test]
    fn it_names_no_holder_whose_process_does_not_hold_the_lock() {
        let (_temp, dir) = data_dir();
        let mut other = std::process::Command::new("sleep")
            .arg("30")
            .spawn()
            .unwrap();
        let holder = File::create(dir.lock_path()).unwrap();
        holder.try_lock().unwrap();
        std::fs::write(dir.lock_path(), format!("{}\n/run/sapling\n", other.id())).unwrap();
        let daemon = Daemon::new();

        let error = DataLock::acquire_within(&dir, &daemon.lock, Duration::ZERO).unwrap_err();

        other.kill().unwrap();
        other.wait().unwrap();
        assert!(
            matches!(error, DataLockError::Held { holder: None, .. }),
            "{error}"
        );
    }

    #[test]
    fn it_finds_the_lock_free_for_a_client_in_a_data_directory_that_does_not_exist() {
        let (temp, _dir) = data_dir();
        let missing = DataDir::at(&temp.path().join("missing"));

        assert!(DataLockFile::open(&missing).unwrap().is_none());
        assert!(!missing.path().exists(), "the client must not create it");
    }

    #[test]
    fn it_finds_the_lock_free_for_a_client_without_a_lock_file() {
        let (_temp, dir) = data_dir();

        assert!(DataLockFile::open(&dir).unwrap().is_none());
        assert!(!dir.lock_path().exists(), "the client must not create it");
    }

    #[test]
    fn it_finds_the_lock_held_for_a_client_while_a_daemon_holds_it() {
        let (_temp, dir) = data_dir();
        let daemon = Daemon::new();
        let held = DataLock::acquire(&dir, &daemon.lock).unwrap();
        let file = DataLockFile::open(&dir).unwrap().unwrap();

        assert!(file.is_held().unwrap());
        #[cfg(target_os = "linux")]
        assert_eq!(
            file.holder(),
            Some(Owner {
                pid: std::process::id(),
                runtime_dir: daemon.runtime_dir().to_path_buf(),
            })
        );
        drop(held);
        assert!(!file.is_held().unwrap());
        // The client released its shared lock at once.
        let _again = DataLock::acquire_within(&dir, &daemon.lock, Duration::ZERO).unwrap();
    }

    #[test]
    fn it_refuses_an_unsafe_data_directory_for_a_client() {
        let (_temp, dir) = data_dir();
        set_mode(dir.path(), 0o755);

        let error = DataLockFile::open(&dir).unwrap_err();

        set_mode(dir.path(), 0o700);
        assert!(matches!(error, DataLockError::DataDir(_)), "{error}");
    }

    #[test]
    fn it_keeps_the_data_directory_that_it_checked() {
        let parent = private_dir("kept");
        let path = parent.path().join("data");
        std::fs::create_dir(&path).unwrap();
        set_mode(&path, 0o700);
        let daemon = Daemon::new();
        let lock = DataLock::acquire(&DataDir::at(&path), &daemon.lock).unwrap();
        let checked = parent.path().join("checked");
        std::fs::rename(&path, &checked).unwrap();
        std::fs::create_dir(&path).unwrap();

        let flags = OFlags::WRONLY | OFlags::CREATE | OFlags::CLOEXEC;
        drop(rustix::fs::openat(lock.dir(), "probe", flags, MODE).unwrap());

        assert!(checked.join("probe").exists());
        assert!(!path.join("probe").exists());
    }

    #[test]
    fn it_keeps_the_lock_file_when_released() {
        let (_temp, dir) = data_dir();
        let daemon = Daemon::new();

        drop(DataLock::acquire(&dir, &daemon.lock).unwrap());

        assert!(dir.lock_path().exists());
        let _again = DataLock::acquire_within(&dir, &daemon.lock, Duration::ZERO).unwrap();
    }

    #[test]
    fn it_replaces_old_contents() {
        let (_temp, dir) = data_dir();
        std::fs::write(
            dir.lock_path(),
            "4123799999\n/a/much/longer/runtime/directory/of/another/daemon\n",
        )
        .unwrap();
        let daemon = Daemon::new();

        let _lock = DataLock::acquire(&dir, &daemon.lock).unwrap();

        let contents = std::fs::read_to_string(dir.lock_path()).unwrap();
        let expected = format!(
            "{}\n{}\n",
            std::process::id(),
            daemon.runtime_dir().display()
        );
        assert_eq!(contents, expected);
    }

    #[test]
    fn it_reads_a_runtime_directory_with_a_newline() {
        let (_temp, dir) = data_dir();
        let parent = private_dir("newline");
        let odd = parent.path().join("odd\nname");
        std::fs::create_dir(&odd).unwrap();
        set_mode(&odd, 0o700);
        let first = InstanceLock::acquire(&RuntimeDir::at(&odd)).unwrap();
        let _held = DataLock::acquire(&dir, &first).unwrap();
        let second = Daemon::new();

        let error = DataLock::acquire_within(&dir, &second.lock, Duration::ZERO).unwrap_err();

        let DataLockError::Held { holder, .. } = error else {
            panic!("expected a held lock, got {error}");
        };
        assert_eq!(holder.unwrap().runtime_dir, odd);
    }

    #[test]
    fn it_does_not_follow_a_symbolic_link_to_the_lock_file() {
        let (temp, dir) = data_dir();
        let target = temp.path().join("elsewhere");
        std::os::unix::fs::symlink(&target, dir.lock_path()).unwrap();
        let daemon = Daemon::new();

        let error = DataLock::acquire(&dir, &daemon.lock).unwrap_err();

        assert!(matches!(error, DataLockError::Open { .. }), "{error}");
        assert!(!target.exists());
    }

    #[test]
    fn it_checks_the_open_data_directory() {
        let (_temp, dir) = data_dir();
        set_mode(dir.path(), 0o755);
        let daemon = Daemon::new();

        let error = DataLock::acquire(&dir, &daemon.lock).unwrap_err();

        set_mode(dir.path(), 0o700);
        assert!(
            matches!(
                error,
                DataLockError::DataDir(DataDirError::OpenMode { mode: 0o755, .. })
            ),
            "{error}"
        );
        assert!(!dir.lock_path().exists());
    }

    #[test]
    fn it_does_not_open_a_data_directory_through_a_symbolic_link() {
        let (temp, _dir) = data_dir();
        let link = temp.path().join("link");
        std::os::unix::fs::symlink(temp.path(), &link).unwrap();
        let daemon = Daemon::new();

        let error = DataLock::acquire(&DataDir::at(&link), &daemon.lock).unwrap_err();

        assert!(
            matches!(
                error,
                DataLockError::DataDir(DataDirError::NotADirectory { .. })
            ),
            "{error}"
        );
        assert!(!link.join("data.lock").exists());
    }
}
