//! The runtime directory: where a client finds its daemon. See PDD001,
//! "Reaching the Daemon".
//!
//! The client and the daemon find the directory by the same rule, and each
//! checks it before use. Only the daemon creates it.

use std::ffi::OsString;
use std::fmt;
use std::fs::Permissions;
use std::io;
use std::os::fd::OwnedFd;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};

use crate::private_dir::{
    self, MODE, Problem, current_uid, has_dot_component, without_trailing_slash,
};

/// The name of the socket file in the runtime directory.
pub const SOCKET_FILE: &str = "sapling.sock";

/// The name of the lock file in the runtime directory.
pub const LOCK_FILE: &str = "sapling.lock";

/// The most bytes a socket path can have. A socket path on Linux must fit in
/// 108 bytes with its terminating null.
pub const SOCKET_PATH_MAX: usize = 107;

/// A runtime directory that was resolved and checked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RuntimeDir {
    path: PathBuf,
}

impl RuntimeDir {
    /// Resolves the runtime directory for a client, and checks it if it
    /// exists. A client never creates the directory.
    pub fn for_client() -> Result<Self, RuntimeDirError> {
        let dir = Self::resolve(|name| std::env::var_os(name), current_uid())?;
        dir.check_socket_path()?;
        dir.check(current_uid())?;
        Ok(dir)
    }

    /// Resolves the runtime directory for the daemon, creates it if it does not
    /// exist, and checks it.
    pub fn for_daemon() -> Result<Self, RuntimeDirError> {
        let dir = Self::resolve(|name| std::env::var_os(name), current_uid())?;
        dir.check_socket_path()?;
        dir.create()?;
        dir.check(current_uid())?;
        Ok(dir)
    }

    /// Resolves the runtime directory from the environment that `var` reads.
    /// An empty variable counts as not set.
    ///
    /// 1. `SAPLING_RUNTIME_DIR`, which must be an absolute path with no `.`
    ///    or `..` component. See [`private_dir::has_dot_component`].
    /// 2. Else `$XDG_RUNTIME_DIR/sapling/`.
    /// 3. Else `sapling-<uid>/` in `$TMPDIR`, or in `/tmp`.
    ///
    /// A relative `XDG_RUNTIME_DIR` or `TMPDIR` counts as not set, as the XDG
    /// Base Directory Specification asks. The path has no trailing `/`, and
    /// symbolic links in it are not resolved. This is the form of `runtimeDir`
    /// in PDD001, and PDD002 gives the data directory the same form.
    fn resolve(var: impl Fn(&str) -> Option<OsString>, uid: u32) -> Result<Self, RuntimeDirError> {
        let var = |name| {
            var(name)
                .filter(|value| !value.is_empty())
                .map(PathBuf::from)
        };

        let path = if let Some(path) = var("SAPLING_RUNTIME_DIR") {
            if !path.is_absolute() {
                return Err(RuntimeDirError::NotAbsolute { path });
            }
            let path = without_trailing_slash(path);
            if has_dot_component(&path) {
                return Err(RuntimeDirError::DotComponent { path });
            }
            path
        } else if let Some(xdg) = var("XDG_RUNTIME_DIR").filter(|path| path.is_absolute()) {
            xdg.join("sapling")
        } else {
            var("TMPDIR")
                .filter(|path| path.is_absolute())
                .unwrap_or_else(|| PathBuf::from("/tmp"))
                .join(format!("sapling-{uid}"))
        };
        Ok(Self {
            path: without_trailing_slash(path),
        })
    }

    /// A runtime directory at `path`, with no resolution and no check.
    #[cfg(test)]
    pub fn at(path: &Path) -> Self {
        Self {
            path: path.to_path_buf(),
        }
    }

    /// The path of the runtime directory.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The path of the socket, `sapling.sock`.
    pub fn socket_path(&self) -> PathBuf {
        self.path.join(SOCKET_FILE)
    }

    /// The path of the instance lock, `sapling.lock`.
    pub fn lock_path(&self) -> PathBuf {
        self.path.join(LOCK_FILE)
    }

    /// Makes sure that the socket path fits in [`SOCKET_PATH_MAX`] bytes.
    fn check_socket_path(&self) -> Result<(), RuntimeDirError> {
        let path = self.socket_path();
        if path.as_os_str().len() > SOCKET_PATH_MAX {
            return Err(RuntimeDirError::SocketPathTooLong { path });
        }
        Ok(())
    }

    /// Creates the directory with mode `0700` if it does not exist. Parent
    /// directories are not created.
    ///
    /// The mode is set again after `mkdir`, because `mkdir` masks the mode with
    /// the umask. Under umask `0277` the directory would be `0500`. It would
    /// pass the check, and the daemon could not write its lock or its socket.
    fn create(&self) -> Result<(), RuntimeDirError> {
        let error = |source| RuntimeDirError::Create {
            dir: self.path.clone(),
            source,
        };
        match std::fs::DirBuilder::new().mode(MODE).create(&self.path) {
            Ok(()) => {
                std::fs::set_permissions(&self.path, Permissions::from_mode(MODE)).map_err(error)
            }
            Err(source) if source.kind() == io::ErrorKind::AlreadyExists => Ok(()),
            Err(source) if source.raw_os_error() == Some(libc::ENOTDIR) => {
                Err(RuntimeDirError::ParentNotADirectory {
                    dir: self.path.clone(),
                })
            }
            Err(source) => Err(error(source)),
        }
    }

    /// Makes sure that the directory, if it exists, is a directory that `uid`
    /// owns and that gives no permission to the group or to others. See
    /// [`private_dir::check`].
    ///
    /// A symbolic link fails the check, so another user cannot redirect the
    /// fallback path in a shared `/tmp`.
    fn check(&self, uid: u32) -> Result<(), RuntimeDirError> {
        private_dir::check(&self.path, uid).map_err(|problem| self.error(problem))
    }

    /// Opens the directory, and checks the open directory again. See
    /// [`private_dir::open`]. A file opened relative to the returned directory
    /// (`openat`) is in the directory that passed.
    pub fn open(&self) -> Result<OwnedFd, RuntimeDirError> {
        private_dir::open(&self.path).map_err(|problem| self.error(problem))
    }

    /// The error for `problem`, which names this directory.
    fn error(&self, problem: Problem) -> RuntimeDirError {
        let dir = self.path.clone();
        match problem {
            Problem::Inspect(source) => RuntimeDirError::Inspect { dir, source },
            Problem::NotADirectory => RuntimeDirError::NotADirectory { dir },
            Problem::ParentNotADirectory => RuntimeDirError::ParentNotADirectory { dir },
            Problem::NotOwned { owner, uid } => RuntimeDirError::NotOwned { dir, owner, uid },
            Problem::OpenMode { mode } => RuntimeDirError::OpenMode { dir, mode },
        }
    }
}

/// A runtime directory that cannot be used. The command exits with code `78`,
/// and with `--json` the client prints the error with kind `runtime_dir`.
#[derive(Debug)]
pub enum RuntimeDirError {
    /// `SAPLING_RUNTIME_DIR` is not an absolute path.
    NotAbsolute { path: PathBuf },
    /// `SAPLING_RUNTIME_DIR` has a `.` or `..` component.
    DotComponent { path: PathBuf },
    /// The socket path has more than [`SOCKET_PATH_MAX`] bytes.
    SocketPathTooLong { path: PathBuf },
    /// The daemon could not create the directory.
    Create { dir: PathBuf, source: io::Error },
    /// The directory could not be inspected.
    Inspect { dir: PathBuf, source: io::Error },
    /// The path exists, but it is not a directory.
    NotADirectory { dir: PathBuf },
    /// A parent of the directory is not a directory.
    ParentNotADirectory { dir: PathBuf },
    /// Another user owns the directory.
    NotOwned { dir: PathBuf, owner: u32, uid: u32 },
    /// The mode of the directory gives permission to the group or to others.
    OpenMode { dir: PathBuf, mode: u32 },
}

impl RuntimeDirError {
    /// The `kind` of this error in the Tonk error envelope.
    pub const KIND: &str = "runtime_dir";
}

impl fmt::Display for RuntimeDirError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotAbsolute { path } => write!(
                f,
                "SAPLING_RUNTIME_DIR must be an absolute path, not {}",
                path.display()
            ),
            Self::DotComponent { path } => write!(
                f,
                "SAPLING_RUNTIME_DIR must be a path with no `.` or `..` component, not {}",
                path.display()
            ),
            Self::SocketPathTooLong { path } => write!(
                f,
                "the socket path {} has {} bytes, over the limit of {SOCKET_PATH_MAX} bytes; \
                 use a shorter runtime directory",
                path.display(),
                path.as_os_str().len()
            ),
            Self::Create { dir, source } => write!(
                f,
                "cannot create the runtime directory {}: {source}",
                dir.display()
            ),
            Self::Inspect { dir, source } => write!(
                f,
                "cannot inspect the runtime directory {}: {source}",
                dir.display()
            ),
            Self::NotADirectory { dir } => write!(
                f,
                "the runtime directory {} is not a directory; a file or a symbolic link is in its place",
                dir.display()
            ),
            Self::ParentNotADirectory { dir } => write!(
                f,
                "cannot use the runtime directory {}: a parent of it is not a directory",
                dir.display()
            ),
            Self::NotOwned { dir, owner, uid } => write!(
                f,
                "the runtime directory {} is owned by uid {owner}, not by the current user \
                 (uid {uid})",
                dir.display()
            ),
            Self::OpenMode { dir, mode } => write!(
                f,
                "the runtime directory {} has mode {mode:04o}, which gives permission to the \
                 group or to others; it must be {MODE:04o}",
                dir.display()
            ),
        }
    }
}

impl std::error::Error for RuntimeDirError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Create { source, .. } | Self::Inspect { source, .. } => Some(source),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::ffi::OsString;
    use std::ops::Deref;
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    use std::path::{Path, PathBuf};

    use super::{RuntimeDir, RuntimeDirError, SOCKET_PATH_MAX, current_uid};

    fn resolve(vars: &[(&str, &str)]) -> Result<RuntimeDir, RuntimeDirError> {
        let vars: HashMap<String, OsString> = vars
            .iter()
            .map(|(name, value)| (name.to_string(), OsString::from(value)))
            .collect();
        RuntimeDir::resolve(|name| vars.get(name).cloned(), 1000)
    }

    fn resolved(vars: &[(&str, &str)]) -> PathBuf {
        resolve(vars).unwrap().path().to_path_buf()
    }

    /// A new, empty directory for one test, with mode `0700`. Dropping it
    /// removes it. Each test has its own directory, with no parent that the
    /// tests share, so no test removes a directory while another creates in it.
    struct Scratch(tempfile::TempDir);

    impl Scratch {
        fn new(name: &str) -> Self {
            let dir = tempfile::Builder::new()
                .prefix(&format!("sapling-unit-{name}-"))
                .tempdir()
                .unwrap();
            set_mode(dir.path(), 0o700);
            Self(dir)
        }
    }

    impl Deref for Scratch {
        type Target = Path;

        fn deref(&self) -> &Path {
            self.0.path()
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            // A test can leave the directory without write permission, which
            // blocks its removal.
            let _ = std::fs::set_permissions(self.0.path(), std::fs::Permissions::from_mode(0o700));
        }
    }

    fn set_mode(path: &Path, mode: u32) {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
    }

    fn mode(path: &Path) -> u32 {
        std::fs::metadata(path).unwrap().permissions().mode() & 0o7777
    }

    #[test]
    fn it_prefers_sapling_runtime_dir() {
        let path = resolved(&[
            ("SAPLING_RUNTIME_DIR", "/srv/sapling"),
            ("XDG_RUNTIME_DIR", "/run/user/1000"),
            ("TMPDIR", "/var/tmp"),
        ]);

        assert_eq!(path, Path::new("/srv/sapling"));
    }

    #[test]
    fn it_rejects_a_relative_sapling_runtime_dir() {
        let error = resolve(&[("SAPLING_RUNTIME_DIR", "relative/dir")]).unwrap_err();

        assert!(matches!(error, RuntimeDirError::NotAbsolute { .. }));
        let message = error.to_string();
        assert!(message.contains("SAPLING_RUNTIME_DIR"), "{message}");
        assert!(message.contains("relative/dir"), "{message}");
    }

    #[test]
    fn it_rejects_a_dot_or_dot_dot_component_in_sapling_runtime_dir() {
        for value in [
            "/srv/sapling/.",
            "/srv/sapling/./",
            "/srv/./sapling",
            "/./srv/sapling",
            "/srv/sapling/..",
            "/srv/sapling/../",
            "/srv/link/../sapling",
            "/..",
        ] {
            let error = resolve(&[("SAPLING_RUNTIME_DIR", value)]).unwrap_err();

            // `Path` equality ignores a `.` that is not at the start, so the
            // bytes are compared.
            let named = value.strip_suffix('/').unwrap_or(value);
            assert!(
                matches!(&error, RuntimeDirError::DotComponent { path } if path.as_os_str() == named),
                "{value}: {error:?}"
            );
            let message = error.to_string();
            assert!(message.contains("SAPLING_RUNTIME_DIR"), "{message}");
            assert!(message.ends_with(named), "{message}");
        }
    }

    #[test]
    fn it_accepts_names_with_dots_that_are_not_dot_components() {
        for value in [
            "/srv/.sapling",
            "/srv/sapling.",
            "/srv/..sapling",
            "/srv/.../x",
        ] {
            assert_eq!(
                resolved(&[("SAPLING_RUNTIME_DIR", value)]).as_os_str(),
                value
            );
        }
    }

    #[test]
    fn it_falls_back_to_xdg_runtime_dir() {
        let path = resolved(&[
            ("XDG_RUNTIME_DIR", "/run/user/1000"),
            ("TMPDIR", "/var/tmp"),
        ]);

        assert_eq!(path, Path::new("/run/user/1000/sapling"));
    }

    #[test]
    fn it_falls_back_to_tmpdir() {
        let path = resolved(&[("TMPDIR", "/var/tmp")]);

        assert_eq!(path, Path::new("/var/tmp/sapling-1000"));
    }

    #[test]
    fn it_falls_back_to_tmp() {
        assert_eq!(resolved(&[]), Path::new("/tmp/sapling-1000"));
    }

    #[test]
    fn it_treats_empty_variables_as_not_set() {
        let path = resolved(&[
            ("SAPLING_RUNTIME_DIR", ""),
            ("XDG_RUNTIME_DIR", ""),
            ("TMPDIR", ""),
        ]);

        assert_eq!(path, Path::new("/tmp/sapling-1000"));
    }

    #[test]
    fn it_ignores_relative_xdg_runtime_dir_and_tmpdir() {
        let path = resolved(&[("XDG_RUNTIME_DIR", "run"), ("TMPDIR", "tmp")]);

        assert_eq!(path, Path::new("/tmp/sapling-1000"));
    }

    #[test]
    fn it_leaves_no_trailing_slash() {
        let table = [
            (
                vec![("SAPLING_RUNTIME_DIR", "/srv/sapling/")],
                "/srv/sapling",
            ),
            (
                vec![("SAPLING_RUNTIME_DIR", "/srv/sapling//")],
                "/srv/sapling",
            ),
            (
                vec![("XDG_RUNTIME_DIR", "/run/user/1000/")],
                "/run/user/1000/sapling",
            ),
            (vec![("TMPDIR", "/var/tmp/")], "/var/tmp/sapling-1000"),
            (vec![("SAPLING_RUNTIME_DIR", "/")], "/"),
        ];

        for (vars, expected) in table {
            let path = resolved(&vars);
            assert_eq!(path.as_os_str(), expected, "{vars:?}");
        }
    }

    #[test]
    fn it_rejects_a_file_or_a_symbolic_link_named_with_a_trailing_slash() {
        let scratch = Scratch::new("trailing-slash");
        let file = scratch.join("file");
        std::fs::write(&file, "").unwrap();
        let target = scratch.join("target");
        std::fs::create_dir(&target).unwrap();
        set_mode(&target, 0o700);
        let link = scratch.join("link");
        std::os::unix::fs::symlink(&target, &link).unwrap();

        for path in [&file, &link] {
            let value = format!("{}/", path.display());
            let dir = resolve(&[("SAPLING_RUNTIME_DIR", &value)]).unwrap();
            assert_eq!(dir.path(), path);

            let errors = [
                dir.check(current_uid()).unwrap_err(),
                dir.open().unwrap_err(),
            ];

            for error in errors {
                assert!(
                    matches!(&error, RuntimeDirError::NotADirectory { dir } if dir == path),
                    "{value}: {error:?}"
                );
            }
        }
    }

    #[test]
    fn it_names_the_socket_and_the_lock_file() {
        let dir = resolve(&[("SAPLING_RUNTIME_DIR", "/srv/sapling")]).unwrap();

        assert_eq!(dir.socket_path(), Path::new("/srv/sapling/sapling.sock"));
        assert_eq!(dir.lock_path(), Path::new("/srv/sapling/sapling.lock"));
    }

    #[test]
    fn it_accepts_a_socket_path_of_107_bytes() {
        // "/" + name + "/sapling.sock" is 107 bytes.
        let name = "a".repeat(SOCKET_PATH_MAX - 1 - "/sapling.sock".len());
        let dir = resolve(&[("SAPLING_RUNTIME_DIR", &format!("/{name}"))]).unwrap();

        assert_eq!(dir.socket_path().as_os_str().len(), 107);
        assert!(dir.check_socket_path().is_ok());
    }

    #[test]
    fn it_rejects_a_socket_path_of_108_bytes() {
        let name = "a".repeat(SOCKET_PATH_MAX - "/sapling.sock".len());
        let dir = resolve(&[("SAPLING_RUNTIME_DIR", &format!("/{name}"))]).unwrap();

        let error = dir.check_socket_path().unwrap_err();

        assert!(matches!(error, RuntimeDirError::SocketPathTooLong { .. }));
        let message = error.to_string();
        assert!(
            message.contains(&dir.socket_path().display().to_string()),
            "{message}"
        );
        assert!(message.contains("108 bytes"), "{message}");
        assert!(message.contains("limit of 107 bytes"), "{message}");
    }

    #[test]
    fn it_creates_the_directory_with_mode_0700() {
        let parent = Scratch::new("create");
        let dir = RuntimeDir {
            path: parent.join("sapling-1000"),
        };

        dir.create().unwrap();

        assert!(dir.path().is_dir());
        assert_eq!(mode(dir.path()), 0o700);
        assert!(dir.check(current_uid()).is_ok());
    }

    #[test]
    fn it_keeps_a_directory_that_exists() {
        let parent = Scratch::new("keep");
        let dir = RuntimeDir {
            path: parent.join("sapling"),
        };
        dir.create().unwrap();
        std::fs::write(dir.path().join("sapling.lock"), "41237").unwrap();

        dir.create().unwrap();

        assert!(dir.path().join("sapling.lock").exists());
    }

    #[test]
    fn it_does_not_create_parent_directories() {
        let parent = Scratch::new("no-parents");
        let dir = RuntimeDir {
            path: parent.join("missing").join("sapling"),
        };

        let error = dir.create().unwrap_err();

        assert!(matches!(error, RuntimeDirError::Create { .. }));
        assert!(!parent.join("missing").exists());
        assert!(
            error
                .to_string()
                .contains(&dir.path().display().to_string()),
            "{error}"
        );
    }

    #[test]
    fn it_accepts_a_directory_that_does_not_exist() {
        let parent = Scratch::new("missing");
        let dir = RuntimeDir {
            path: parent.join("sapling"),
        };

        assert!(dir.check(current_uid()).is_ok());
        assert!(!dir.path().exists(), "the check must not create it");
    }

    #[test]
    fn it_rejects_a_directory_open_to_the_group_or_others() {
        let scratch = Scratch::new("open-mode");
        let dir = RuntimeDir {
            path: scratch.to_path_buf(),
        };

        for open in [0o755, 0o750, 0o705, 0o710, 0o701, 0o720, 0o702] {
            set_mode(dir.path(), open);

            let error = dir.check(current_uid()).unwrap_err();

            assert!(
                matches!(error, RuntimeDirError::OpenMode { .. }),
                "{open:o}"
            );
            let message = error.to_string();
            assert!(
                message.contains(&dir.path().display().to_string()),
                "{message}"
            );
            assert!(message.contains(&format!("{open:04o}")), "{message}");
        }
        set_mode(dir.path(), 0o700);
    }

    #[test]
    fn it_accepts_a_private_directory() {
        let scratch = Scratch::new("private");
        let dir = RuntimeDir {
            path: scratch.to_path_buf(),
        };

        for private in [0o700, 0o500] {
            set_mode(dir.path(), private);
            assert!(dir.check(current_uid()).is_ok(), "{private:o}");
        }
        set_mode(dir.path(), 0o700);
    }

    #[test]
    fn it_rejects_a_directory_that_another_user_owns() {
        let scratch = Scratch::new("owner");
        let dir = RuntimeDir {
            path: scratch.to_path_buf(),
        };
        let owner = std::fs::metadata(dir.path()).unwrap().uid();
        let other = owner.wrapping_add(1);

        let error = dir.check(other).unwrap_err();

        assert!(matches!(error, RuntimeDirError::NotOwned { .. }));
        let message = error.to_string();
        assert!(
            message.contains(&dir.path().display().to_string()),
            "{message}"
        );
    }

    #[test]
    fn it_rejects_a_file_in_place_of_the_directory() {
        let parent = Scratch::new("file");
        let dir = RuntimeDir {
            path: parent.join("sapling"),
        };
        std::fs::write(dir.path(), "").unwrap();

        let error = dir.check(current_uid()).unwrap_err();

        assert!(matches!(error, RuntimeDirError::NotADirectory { .. }));
        assert!(
            error
                .to_string()
                .contains(&dir.path().display().to_string()),
            "{error}"
        );
    }

    #[test]
    fn it_rejects_a_symbolic_link_in_place_of_the_directory() {
        let parent = Scratch::new("symlink");
        let target = parent.join("target");
        std::fs::create_dir(&target).unwrap();
        set_mode(&target, 0o700);
        let dir = RuntimeDir {
            path: parent.join("sapling"),
        };
        std::os::unix::fs::symlink(&target, dir.path()).unwrap();

        let error = dir.check(current_uid()).unwrap_err();

        assert!(matches!(error, RuntimeDirError::NotADirectory { .. }));
    }

    #[test]
    fn it_names_a_parent_that_is_not_a_directory() {
        let scratch = Scratch::new("parent-file");
        std::fs::write(scratch.join("file"), "").unwrap();
        let dir = RuntimeDir {
            path: scratch.join("file/sapling"),
        };

        let errors = [
            dir.create().unwrap_err(),
            dir.check(current_uid()).unwrap_err(),
            dir.open().unwrap_err(),
        ];

        for error in errors {
            assert!(
                matches!(&error, RuntimeDirError::ParentNotADirectory { dir: path } if path == dir.path()),
                "{error:?}"
            );
            let message = error.to_string();
            assert!(message.contains("runtime directory"), "{message}");
            assert!(
                message.contains("a parent of it is not a directory"),
                "{message}"
            );
        }
    }

    #[test]
    fn it_names_a_file_in_place_of_the_directory_when_it_opens_it() {
        let scratch = Scratch::new("open-file");
        let dir = RuntimeDir {
            path: scratch.join("sapling"),
        };
        std::fs::write(dir.path(), "").unwrap();

        let error = dir.open().unwrap_err();

        assert!(
            matches!(error, RuntimeDirError::NotADirectory { .. }),
            "{error:?}"
        );
    }
}
