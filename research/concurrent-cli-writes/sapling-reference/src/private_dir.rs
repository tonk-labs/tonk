//! A private directory: a directory that the current user owns and that gives
//! no permission to the group or to others. The runtime directory (PDD001,
//! "Reaching the Daemon") and the data directory (PDD002, "The Data
//! Directory") are both private, and both use this one check.
//!
//! A [`Problem`] names what is wrong with a directory, but not which directory
//! it is. The runtime directory and the data directory each turn it into an
//! error of their own, which names the directory.

use std::ffi::OsStr;
use std::fs::{Metadata, OpenOptions};
use std::io;
use std::os::fd::OwnedFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

/// The mode the daemon creates a private directory with.
pub const MODE: u32 = 0o700;

/// The permission bits that must be clear: any access for the group or for
/// others.
const GROUP_AND_OTHERS: u32 = 0o077;

/// What is wrong with a private directory.
#[derive(Debug)]
pub enum Problem {
    /// The directory could not be inspected.
    Inspect(io::Error),
    /// The path exists, but it is not a directory.
    NotADirectory,
    /// A parent of the directory is not a directory.
    ParentNotADirectory,
    /// Another user owns the directory.
    NotOwned { owner: u32, uid: u32 },
    /// The mode of the directory gives permission to the group or to others.
    OpenMode { mode: u32 },
}

/// The effective user id of this process.
pub fn current_uid() -> u32 {
    rustix::process::geteuid().as_raw()
}

/// `path` with each trailing `/` removed, except for the root itself. The
/// runtime directory and the data directory both have this form (PDD002, "The
/// Data Directory").
///
/// The check needs it. Through a trailing `/`, a call on the path follows a
/// symbolic link at the path, and on a file at the path it fails with
/// `ENOTDIR`, as if a parent were not a directory.
pub fn without_trailing_slash(path: PathBuf) -> PathBuf {
    let mut bytes = path.as_os_str().as_bytes();
    while bytes.len() > 1 && bytes.ends_with(b"/") {
        bytes = &bytes[..bytes.len() - 1];
    }
    PathBuf::from(OsStr::from_bytes(bytes))
}

/// Whether `path` has a `.` or a `..` component. A variable that names the
/// runtime directory or the data directory itself must have none.
///
/// The check reads the last component without following it, and a dot
/// component defeats that. Through `link/.` or `link/sub/..`, a call on the
/// path resolves the symbolic link `link`. The path is not normalized
/// instead: `link/..` is the parent of the target of `link` to the kernel,
/// and only a resolution of `link` gives it. The bytes are read, because
/// [`Path::components`] drops each `.` that is not at the start.
pub fn has_dot_component(path: &Path) -> bool {
    path.as_os_str()
        .as_bytes()
        .split(|&byte| byte == b'/')
        .any(|component| component == b"." || component == b"..")
}

/// Makes sure that the directory at `path`, if it exists, is a directory that
/// `uid` owns and that gives no permission to the group or to others. A
/// missing directory passes.
///
/// The check does not follow a symbolic link, so a symbolic link fails it.
/// Another user cannot redirect a path in a shared `/tmp`.
pub fn check(path: &Path, uid: u32) -> Result<(), Problem> {
    match std::fs::symlink_metadata(path) {
        Ok(metadata) => check_metadata(&metadata, uid),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(source) => Err(path_problem(source)),
    }
}

/// Opens the directory at `path`, and checks the open directory again.
///
/// [`check`] reads the path. A directory in a writable parent can be swapped
/// after that check. This open does not follow a symbolic link, and its check
/// reads the open directory (`fstat`), not the path. A file opened relative to
/// the returned directory (`openat`) is in the directory that passed.
///
/// A missing directory fails with [`Problem::Inspect`] and an error of kind
/// [`io::ErrorKind::NotFound`].
pub fn open(path: &Path) -> Result<OwnedFd, Problem> {
    let opened = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(path);
    let opened = match opened {
        Ok(opened) => opened,
        // `O_NOFOLLOW` fails with `ELOOP` on a symbolic link, and
        // `O_DIRECTORY` fails with `ENOTDIR` on anything else. A parent that
        // is not a directory, or a loop of links in a parent, fails with the
        // same errors, and then nothing is at the path itself.
        Err(error) if matches!(error.raw_os_error(), Some(libc::ELOOP | libc::ENOTDIR)) => {
            return Err(match std::fs::symlink_metadata(path) {
                Ok(_) => Problem::NotADirectory,
                Err(_) => path_problem(error),
            });
        }
        Err(source) => return Err(path_problem(source)),
    };
    let metadata = opened.metadata().map_err(Problem::Inspect)?;
    check_metadata(&metadata, current_uid())?;
    Ok(opened.into())
}

/// Makes sure that `metadata` describes a directory that `uid` owns and that
/// gives no permission to the group or to others.
fn check_metadata(metadata: &Metadata, uid: u32) -> Result<(), Problem> {
    if !metadata.is_dir() {
        return Err(Problem::NotADirectory);
    }
    if metadata.uid() != uid {
        return Err(Problem::NotOwned {
            owner: metadata.uid(),
            uid,
        });
    }
    let mode = metadata.permissions().mode() & 0o7777;
    if mode & GROUP_AND_OTHERS != 0 {
        return Err(Problem::OpenMode { mode });
    }
    Ok(())
}

/// The problem for `source`, which a system call on the path of a directory
/// returned. From a call on a path, rather than an `O_DIRECTORY` open of it,
/// `ENOTDIR` means that a parent component is not a directory.
fn path_problem(source: io::Error) -> Problem {
    if source.raw_os_error() == Some(libc::ENOTDIR) {
        Problem::ParentNotADirectory
    } else {
        Problem::Inspect(source)
    }
}
