//! Space registry: named spaces, canonical storage, selection.
//!
//! A *space* is a named entry in `spaces.json` mapping to the *site*
//! directory that backs it (see [`crate::site`]). The registry and
//! the canonical site directories live under the platform data dir
//! (`~/Library/Application Support/tonk/` on macOS), next to
//! `telemetry.json` / `update.json`:
//!
//! ```text
//! tonk/
//!   spaces.json      registry: name → site path plus directory
//!                    bindings
//!   spaces/<name>/   canonical site dirs
//! ```
//!
//! Selection resolves `--space` > `TONK_SPACE` > a directory
//! binding (the nearest bound ancestor of the cwd). The flag and env
//! forms are per-invocation / per-process; bindings persist that
//! choice for sessions that live in a directory. A directory is only
//! ever a key into the registry — it never locates or contains space
//! data.
//!
//! `spaces.json` stores absolute, expanded paths so applications
//! built on tonk can resolve a name with zero path logic. Writes
//! go through a temp file + atomic rename. A corrupt registry is a
//! hard error naming the file — never silently recreated.
//!
//! A pre-rename registry and site root remain readable. The first command to
//! touch that layout converts the store in place (see [`SpaceStore::load`]).
//! Nothing writes the retired spelling back, so conversion happens once. An
//! older `tonk` sharing the same data directory then stops seeing these spaces,
//! but does not destroy them because its unknown-field sink round-trips what it
//! cannot read.

use std::collections::BTreeMap;
use std::fs::{File, OpenOptions};
use std::io::Write as _;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use thiserror::Error;
use tonk_schema::{RepositoryName, prelude::DidExt as _};

/// Canonical environment variable naming the space to use.
pub const SPACE_ENV: &str = "TONK_SPACE";

/// Environment variable overriding the directory that holds
/// `spaces.json` and the canonical `spaces/` root, so tests can
/// isolate state (same pattern as `TONK_TELEMETRY_STATE`).
pub const STATE_ENV: &str = "TONK_SPACES_STATE";

/// File name of the registry inside the store directory.
const REGISTRY_FILE: &str = "spaces.json";

/// Cross-process lock covering one complete registry mutation.
const REGISTRY_LOCK_FILE: &str = "spaces.lock";

/// Cross-process lock serializing site initialization without blocking
/// account-state mutations that also need the registry.
const CREATION_LOCK_FILE: &str = "spaces.create.lock";

/// Pre-rename registry filename, read once and migrated away. See
/// [`SpaceStore::load`].
const LEGACY_REGISTRY_FILE: &str = "spots.json";

/// Directory name (inside the store) holding canonical site dirs.
const SPACES_DIRNAME: &str = "spaces";

/// Pre-rename canonical-site directory name, moved once on migration.
const LEGACY_SPACES_DIRNAME: &str = "spots";

/// On-disk registry: one entry per space plus directory bindings.
/// `BTreeMap` keeps listing and serialization order stable.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Registry {
    /// Compatibility sink for registries written before directory
    /// bindings replaced the machine-global selection. It is never
    /// consulted or written back.
    #[serde(default, rename = "current", skip_serializing)]
    legacy_current: Option<String>,
    /// Name → entry. Paths inside are absolute and expanded.
    ///
    /// The alias reads the pre-rename registry key. It must be an alias rather
    /// than a bare rename because [`Registry::extra`] would otherwise swallow
    /// the legacy field into the unknown-field sink and report a populated
    /// installation as empty.
    #[serde(default, alias = "spots")]
    pub spaces: BTreeMap<String, SpaceEntry>,
    /// Directories bound to a space, keyed by canonicalized absolute
    /// path. A top-level map rather than a list inside each entry: a
    /// key cannot repeat, so "one directory, one space" is structural
    /// rather than enforced.
    #[serde(
        default,
        alias = "attachments",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub bindings: BTreeMap<PathBuf, String>,
    /// The account this installation is currently signed into, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<AccountRecord>,
    /// Fields this binary does not recognise. `spaces.json` is a public
    /// format other applications read and rewrite directly, and this
    /// binary is not necessarily the newest one touching it — an
    /// older `tonk` (stable channel, pre-`tonk update`) or a
    /// third-party writer must not silently drop a field it has never
    /// heard of just because it round-tripped the registry.
    #[serde(flatten)]
    extra: serde_json::Map<String, serde_json::Value>,
}

/// One registered space.
///
/// A binding and nothing else. Which account owns a space is read from the
/// space's own roster, not recorded beside it: a tag here could drift from
/// the delegation chains the access service actually validates, with nothing
/// checking it, and a member device could never learn the owner of a space it
/// merely joined.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct SpaceEntry {
    /// Explicit scoped credentials for a connection. These public identifiers
    /// select credentials; they do not replace UCAN validation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connection: Option<crate::connections::ConnectionBinding>,
    /// Absolute path to the site directory backing this space.
    pub site: PathBuf,
}

impl SpaceEntry {
    /// An entry for `site`.
    pub fn at(site: impl Into<PathBuf>) -> Self {
        Self {
            site: site.into(),
            connection: None,
        }
    }
}

/// The one account this installation is signed into.
///
/// Tonk is signed into at most one account at a time: linking replaces this
/// record, logout clears it. Signing out touches nothing else — not replicas,
/// not the profile, not retained delegations — so every registered space
/// stays open, and the account only parameterizes account-service operations.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct AccountRecord {
    /// Immutable account-root DID.
    pub root: String,
    /// Origin that hosted the most recent successful ceremony.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ceremony_origin: Option<String>,
    /// Provider-matched default content endpoint.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub access_remote: Option<String>,
    /// Unknown forward-compatible fields.
    #[serde(flatten)]
    extra: serde_json::Map<String, serde_json::Value>,
}

impl AccountRecord {
    /// A record for a freshly linked account root.
    pub fn new(root: impl Into<String>) -> Self {
        Self {
            root: root.into(),
            ceremony_origin: None,
            access_remote: None,
            extra: serde_json::Map::new(),
        }
    }
}

/// Where a resolution's space name came from. Surfaced in status
/// and error output so a session can always tell what it is about
/// to touch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    /// `--space` flag.
    Flag,
    /// [`SPACE_ENV`] environment variable.
    Env,
    /// A binding on the cwd or one of its ancestors. Carries the
    /// bound directory, so output can say *which* one answered.
    Directory(PathBuf),
}

impl std::fmt::Display for Source {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Source::Flag => f.write_str("flag"),
            Source::Env => f.write_str("env"),
            Source::Directory(directory) => write!(f, "directory {}", directory.display()),
        }
    }
}

/// A successful resolution: which space, where its site lives, and
/// which selection mechanism picked it.
#[derive(Debug, Clone, PartialEq)]
pub struct Resolved {
    /// The space's registry name.
    pub name: String,
    /// Absolute path to the site directory.
    pub site: PathBuf,
    /// Which selection mechanism named it.
    pub source: Source,
}

/// Failure modes for registry access and resolution.
#[derive(Debug, Error)]
pub enum SpaceError {
    /// Spaces exist but neither the process nor cwd selects one.
    #[error(
        "no space active for this directory; run `tonk space use <name>`, \
         pass --space, or set TONK_SPACE"
    )]
    NoSelection,
    /// The registry has zero spaces — selection is moot; the fix is
    /// creating one.
    #[error(
        "no spaces registered; create one with `tonk space new <name>` \
         (add --site <path> to adopt an existing .tonk directory)"
    )]
    NothingRegistered,
    /// A name that isn't in the registry.
    #[error("unknown space '{name}'{}", unknown_hint(.available, .binding))]
    Unknown {
        /// The name that failed to resolve.
        name: String,
        /// Every registered name, for the error hint.
        available: Vec<String>,
        /// The bound directory that produced this name, when
        /// resolution got here via [`Source::Directory`]. `None` for
        /// the flag/env cases, which have no directory to blame and
        /// no `unbind` to suggest.
        binding: Option<PathBuf>,
    },
    /// `space unbind` against a directory with no binding of its
    /// own. Matching is exact on purpose — unbinding a whole project
    /// because someone typed `unbind` three levels down inside it is
    /// not a recoverable surprise — so the ancestor that *is*
    /// bound goes in the message instead.
    #[error("no binding at {directory}{}", unbind_hint(.ancestor))]
    NotBound {
        /// The directory that was asked about.
        directory: PathBuf,
        /// The nearest bound ancestor, for the error hint.
        ancestor: Option<(PathBuf, String)>,
    },
    /// `space new` against a name that already exists. Re-pointing
    /// is an explicit `rm` + `new`, never an overwrite.
    #[error(
        "space '{0}' already exists; to re-point the name run \
         `tonk space rm {0} --keep-data` first, or `tonk space rm {0}` \
         to delete its data as well"
    )]
    Exists(String),
    /// The registry file exists but doesn't parse. Deliberately
    /// not self-healing: silently recreating it would orphan every
    /// registered space.
    #[error("corrupt space registry at {path}: {detail}")]
    Corrupt {
        /// Path to the offending `spaces.json`.
        path: PathBuf,
        /// The serde error text.
        detail: String,
    },
    /// A name outside the allowed slug. Canonical names become
    /// directory names, so the alphabet is conservative.
    #[error("invalid space name '{0}': use [a-z0-9][a-z0-9-_]*")]
    InvalidName(String),
    /// The platform reports no data directory (no home).
    #[error("could not determine the platform data directory")]
    NoDataDir,
    /// Site bootstrap (`space new`) failed inside the site layer.
    #[error("failed to initialize site: {0}")]
    Init(String),
    /// `space transplant` failed inside the site layer.
    #[error("transplant failed: {0}")]
    Transplant(String),
    /// Registry or site-directory I/O.
    #[error("{0}")]
    Io(String),
    /// Both the pre-rename and current canonical roots contain data.
    #[error(
        "cannot convert the legacy space store because both {legacy} and {current} exist; move or merge one root explicitly"
    )]
    ConflictingRoots {
        /// Pre-rename canonical-site root.
        legacy: PathBuf,
        /// Current canonical-site root.
        current: PathBuf,
    },
}

/// Hint suffix for [`SpaceError::Unknown`]: list what is registered,
/// or point at `space new` when nothing is; when the name came from a
/// directory binding, name the directory too and point at `space
/// unbind` — otherwise the error reads as coming from nowhere, and
/// there is no obvious way to clear it.
fn unknown_hint(available: &[String], binding: &Option<PathBuf>) -> String {
    let registered = if available.is_empty() {
        "; none registered (create one with `tonk space new <name>`)".to_string()
    } else {
        format!("; registered: {}", available.join(", "))
    };
    match binding {
        Some(directory) => format!(
            "{registered}; via binding at {directory} — clear it with `tonk space unbind {directory}`",
            directory = directory.display(),
        ),
        None => registered,
    }
}

/// Hint suffix for [`SpaceError::NotBound`]: name the bound ancestor,
/// so the fix is a `cd` away.
fn unbind_hint(ancestor: &Option<(PathBuf, String)>) -> String {
    match ancestor {
        Some((directory, name)) => {
            format!("; {} is bound to {name}", directory.display())
        }
        None => String::new(),
    }
}

/// Handle on the space state directory. All registry reads and
/// writes go through one of these; tests construct it with
/// [`SpaceStore::at`] over a tempdir so nothing touches the user's
/// real data dir and no test ever mutates process-global env.
#[derive(Debug, Clone)]
pub struct SpaceStore {
    dir: PathBuf,
}

/// Exclusive token covering one complete registry read/modify/write.
///
/// Callers load and save through this value so they cannot accidentally
/// release the OS lock between reading a snapshot and publishing its update.
pub struct RegistryWriteGuard {
    _file: File,
    store: SpaceStore,
}

impl RegistryWriteGuard {
    /// Load the registry while retaining the exclusive mutation lock.
    pub fn load(&self) -> Result<Registry, SpaceError> {
        self.store.load_under_guard()
    }

    /// Publish the updated registry while retaining the exclusive lock.
    pub fn save(&self, registry: &Registry) -> Result<(), SpaceError> {
        self.store.save_unlocked(registry)
    }
}

impl SpaceStore {
    /// The real store: [`STATE_ENV`] override, else the platform
    /// data dir (`dirs::data_dir()/tonk`, the same base telemetry
    /// and update state use).
    pub fn open() -> Result<Self, SpaceError> {
        if let Ok(dir) = crate::invocation::var(STATE_ENV)
            && !dir.is_empty()
        {
            return Ok(Self { dir: dir.into() });
        }
        let base = dirs::data_dir().ok_or(SpaceError::NoDataDir)?;
        Ok(Self {
            dir: base.join("tonk"),
        })
    }

    /// A store rooted at an explicit directory (tests).
    pub fn at(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    /// Root directory containing this profile's space and account state.
    pub fn root(&self) -> &Path {
        &self.dir
    }

    /// Path to `spaces.json` inside this store.
    pub fn registry_path(&self) -> PathBuf {
        self.dir.join(REGISTRY_FILE)
    }

    /// Dedicated account-system repository directory.
    ///
    /// It is a sibling of `spaces/`, never a registered space and never written
    /// to `spaces.json`.
    pub fn account_dir(&self) -> PathBuf {
        self.dir.join("account")
    }

    /// Canonical site directory for `name` inside this store.
    /// Purely a path computation — nothing is created.
    pub fn canonical_site(&self, name: &str) -> PathBuf {
        self.dir.join(SPACES_DIRNAME).join(name)
    }

    /// The root holding canonical site directories.
    pub fn spaces_root(&self) -> PathBuf {
        self.dir.join(SPACES_DIRNAME)
    }

    /// Acquire the exclusive cross-process registry mutation guard.
    pub fn write_guard(&self) -> Result<RegistryWriteGuard, SpaceError> {
        std::fs::create_dir_all(&self.dir)
            .map_err(|e| SpaceError::Io(format!("could not create {}: {e}", self.dir.display())))?;
        let path = self.dir.join(REGISTRY_LOCK_FILE);
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(&path)
            .map_err(|e| {
                SpaceError::Io(format!(
                    "could not open registry lock {}: {e}",
                    path.display()
                ))
            })?;
        crate::invocation::lock(&file, true).map_err(|e| {
            SpaceError::Io(format!(
                "could not acquire registry lock {}: {e}",
                path.display()
            ))
        })?;
        Ok(RegistryWriteGuard {
            _file: file,
            store: self.clone(),
        })
    }

    /// Canonical site directories that no registry entry names.
    ///
    /// These are left by `tonk space rm --keep-data` (and by a
    /// hand-edited `spaces.json`). They are invisible to every other
    /// command yet still occupy their names: `tonk join --name x` and
    /// `tonk account space pull --name x` both refuse to write over
    /// one. Listing them is what makes that state recoverable instead
    /// of merely confusing.
    ///
    /// A store whose `spaces/` directory cannot be read has no
    /// orphans to report — this is a diagnostic, never a reason to
    /// fail a command that was otherwise fine.
    pub fn orphaned_sites(&self, registry: &Registry) -> Vec<PathBuf> {
        let registered: Vec<PathBuf> = registry
            .spaces
            .values()
            .map(|entry| canonical(&entry.site))
            .collect();
        let Ok(entries) = std::fs::read_dir(self.spaces_root()) else {
            return Vec::new();
        };
        // Canonicalized on the way out, not just for the comparison:
        // these paths get printed as `--site` arguments, and a path
        // that doesn't compare equal to the one `space new` would
        // register is a path that re-creates this same confusion.
        let mut orphans: Vec<PathBuf> = entries
            .flatten()
            .filter(|entry| entry.path().is_dir())
            .filter(|entry| !crate::staged_directory::is_staged_directory(&entry.path()))
            .map(|entry| canonical(&entry.path()))
            .filter(|path| !registered.contains(path))
            .collect();
        orphans.sort();
        orphans
    }

    /// Path to the pre-rename registry, read once by [`Self::load`].
    fn legacy_registry_path(&self) -> PathBuf {
        self.dir.join(LEGACY_REGISTRY_FILE)
    }

    /// The pre-rename root of canonical site directories.
    fn legacy_spaces_root(&self) -> PathBuf {
        self.dir.join(LEGACY_SPACES_DIRNAME)
    }

    /// Load the registry. A missing file is an empty registry (the
    /// pre-first-use state); an unparseable one is
    /// [`SpaceError::Corrupt`].
    ///
    /// An installation still on the pre-rename layout is converted here
    /// first — see [`Self::adopt_legacy_layout_unlocked`] — because this is the
    /// first place any command touches the registry, and a store that
    /// reported itself empty would read as "no spaces registered" to
    /// someone holding a full one.
    pub fn load(&self) -> Result<Registry, SpaceError> {
        let path = self.registry_path();
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                // An empty current and legacy store is a read-only result:
                // do not create the state directory or its lock merely to
                // report an empty registry. Re-check current to close the
                // race with a writer that published between the two reads.
                if !self.legacy_registry_path().exists() {
                    return match std::fs::read_to_string(&path) {
                        Ok(text) => serde_json::from_str(&text).map_err(|e| SpaceError::Corrupt {
                            path,
                            detail: e.to_string(),
                        }),
                        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                            Ok(Registry::default())
                        }
                        Err(e) => Err(SpaceError::Io(format!(
                            "could not read {}: {e}",
                            path.display()
                        ))),
                    };
                }
                // Reading a legacy registry remains useful from an explicitly
                // read-only mounted directory. Otherwise conversion is a
                // registry mutation and must re-check state under the lock.
                if std::fs::metadata(&self.dir)
                    .map(|metadata| metadata.permissions().readonly())
                    .unwrap_or(false)
                {
                    return self.adopt_legacy_layout_unlocked();
                }
                let guard = self.write_guard()?;
                return guard.load();
            }
            Err(e) => {
                return Err(SpaceError::Io(format!(
                    "could not read {}: {e}",
                    path.display()
                )));
            }
        };
        serde_json::from_str(&text).map_err(|e| SpaceError::Corrupt {
            path,
            detail: e.to_string(),
        })
    }

    /// Load the current registry or convert the legacy layout while the
    /// caller retains the mutation lock.
    fn load_under_guard(&self) -> Result<Registry, SpaceError> {
        let path = self.registry_path();
        match std::fs::read_to_string(&path) {
            Ok(text) => serde_json::from_str(&text).map_err(|e| SpaceError::Corrupt {
                path,
                detail: e.to_string(),
            }),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                self.adopt_legacy_layout_unlocked()
            }
            Err(e) => Err(SpaceError::Io(format!(
                "could not read {}: {e}",
                path.display()
            ))),
        }
    }

    /// Convert a pre-rename registry and site root to the current layout,
    /// returning the registry either way.
    ///
    /// Only reached when `spaces.json` is absent, so a converted store never
    /// pays for this again. The site directory moves first, the rewritten
    /// registry lands atomically second, and the legacy registry is removed
    /// last. A crash before the write leaves the old registry naming
    /// directories that have moved; the next run fixes those paths without
    /// consulting the filesystem. The caller retains the registry lock, or
    /// an explicitly read-only store makes conversion impossible.
    ///
    /// Failure is an error rather than an empty registry: silently reporting
    /// zero spaces to someone who has ten is the one outcome worse than
    /// refusing to run.
    fn adopt_legacy_layout_unlocked(&self) -> Result<Registry, SpaceError> {
        let legacy_path = self.legacy_registry_path();
        let text = match std::fs::read_to_string(&legacy_path) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let current = self.registry_path();
                return match std::fs::read_to_string(&current) {
                    Ok(text) => serde_json::from_str(&text).map_err(|e| SpaceError::Corrupt {
                        path: current,
                        detail: e.to_string(),
                    }),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Registry::default()),
                    Err(e) => Err(SpaceError::Io(format!(
                        "could not read {}: {e}",
                        current.display()
                    ))),
                };
            }
            Err(e) => {
                return Err(SpaceError::Io(format!(
                    "could not read {}: {e}",
                    legacy_path.display()
                )));
            }
        };
        let mut registry: Registry =
            serde_json::from_str(&text).map_err(|e| SpaceError::Corrupt {
                path: legacy_path.clone(),
                detail: e.to_string(),
            })?;

        // Reading remains useful on a mounted or permissioned read-only
        // data directory. Leave the legacy paths intact and retry the
        // conversion on a later writable invocation.
        if std::fs::metadata(&self.dir)
            .map(|metadata| metadata.permissions().readonly())
            .unwrap_or(false)
        {
            return Ok(registry);
        }

        let (legacy_root, root) = (self.legacy_spaces_root(), self.spaces_root());
        if legacy_root.is_dir() && root.exists() {
            return Err(SpaceError::ConflictingRoots {
                legacy: legacy_root,
                current: root,
            });
        }
        if legacy_root.is_dir() && !root.exists() {
            std::fs::rename(&legacy_root, &root).map_err(|e| {
                SpaceError::Io(format!(
                    "could not move {} to {}: {e}",
                    legacy_root.display(),
                    root.display()
                ))
            })?;
        }
        for entry in registry.spaces.values_mut() {
            if let Ok(relative) = entry.site.strip_prefix(&legacy_root) {
                entry.site = root.join(relative);
            }
        }

        self.save_unlocked(&registry)?;
        // Best-effort: the store is already correct without it, and a
        // read-only data dir is not a reason to fail every command. What
        // it costs is a stale file an older `tonk` would still write to.
        let _ = std::fs::remove_file(&legacy_path);
        Ok(registry)
    }

    /// Persist one complete registry value under an internally acquired lock.
    /// Callers that loaded a value for mutation must instead retain a
    /// [`RegistryWriteGuard`] across both load and save.
    pub fn save(&self, registry: &Registry) -> Result<(), SpaceError> {
        let guard = self.write_guard()?;
        guard.save(registry)
    }

    /// Write and atomically publish a registry while the caller holds the
    /// cross-process mutation lock.
    fn save_unlocked(&self, registry: &Registry) -> Result<(), SpaceError> {
        std::fs::create_dir_all(&self.dir)
            .map_err(|e| SpaceError::Io(format!("could not create {}: {e}", self.dir.display())))?;
        let path = self.registry_path();
        let text = serde_json::to_string_pretty(registry)
            .map_err(|e| SpaceError::Io(format!("could not serialize registry: {e}")))?;
        let mut tmp = tempfile::NamedTempFile::new_in(&self.dir).map_err(|e| {
            SpaceError::Io(format!(
                "could not create a temporary registry beside {}: {e}",
                path.display()
            ))
        })?;
        tmp.write_all(text.as_bytes()).map_err(|e| {
            SpaceError::Io(format!(
                "could not write temporary registry {}: {e}",
                tmp.path().display()
            ))
        })?;
        tmp.as_file_mut().sync_all().map_err(|e| {
            SpaceError::Io(format!(
                "could not sync temporary registry {}: {e}",
                tmp.path().display()
            ))
        })?;
        tmp.persist(&path).map_err(|e| {
            SpaceError::Io(format!(
                "could not move {} into place at {}: {}",
                e.file.path().display(),
                path.display(),
                e.error
            ))
        })?;
        #[cfg(unix)]
        File::open(&self.dir)
            .and_then(|dir| dir.sync_all())
            .map_err(|e| {
                SpaceError::Io(format!(
                    "registry was replaced at {}, but its directory could not be synced: {e}",
                    path.display()
                ))
            })?;
        Ok(())
    }

    /// The account this installation is signed into, if any.
    pub fn account(&self) -> Result<Option<AccountRecord>, SpaceError> {
        let recorded = self.load()?.account;
        match crate::account_session::registry_account(self)
            .map_err(|error| SpaceError::Io(error.to_string()))?
        {
            None => Ok(recorded),
            Some(None) => Ok(None),
            Some(Some(active)) => {
                let mut record = recorded
                    .filter(|record| record.root == active.root_did)
                    .unwrap_or_else(|| AccountRecord::new(active.root_did));
                record.access_remote = active.remote;
                Ok(Some(record))
            }
        }
    }

    /// Record (or clear) the signed-in account.
    pub fn set_account(&self, account: Option<AccountRecord>) -> Result<(), SpaceError> {
        let guard = self.write_guard()?;
        let mut registry = guard.load()?;
        registry.account = account;
        guard.save(&registry)
    }

    /// Resolve the space a command should operate on.
    ///
    /// Strict precedence: `flag` (`--space`) > `env` ([`SPACE_ENV`],
    /// already read and empty-filtered by the caller) > a directory
    /// binding at or above `cwd`.
    ///
    /// `cwd` is passed in rather than read here so nothing depends on
    /// process-global state, and it is only ever a key into the
    /// registry: the directory never locates site data.
    ///
    /// `SPACE_ENV` outranks bindings deliberately. A harness that
    /// pinned a space for the process must not be overridden by
    /// whatever directory it happened to launch in.
    pub fn resolve(
        &self,
        flag: Option<&str>,
        env: Option<&str>,
        cwd: Option<&Path>,
    ) -> Result<Resolved, SpaceError> {
        let registry = self.load()?;
        let (name, source) = if let Some(name) = flag {
            (name.to_owned(), Source::Flag)
        } else if let Some(name) = env {
            (name.to_owned(), Source::Env)
        } else if let Some((directory, name)) =
            cwd.and_then(|cwd| directory_binding(&registry, cwd))
        {
            (name, Source::Directory(directory))
        } else if registry.spaces.is_empty() {
            return Err(SpaceError::NothingRegistered);
        } else {
            return Err(SpaceError::NoSelection);
        };
        match registry.spaces.get(&name) {
            // Resolution never consults the signed-in account. Editing a
            // replica this device holds is unrestricted; the only enforcement
            // that is real happens at the service boundary, against the
            // space's own delegation chain.
            Some(entry) => Ok(Resolved {
                name,
                site: entry.site.clone(),
                source,
            }),
            None => {
                // Name the bound directory in the error too, when
                // that is where the name came from — otherwise an
                // orphaned binding (the registered space was
                // removed by hand or by `space rm` on another
                // machine) reads as an unexplained failure with no
                // way to clear it.
                let binding = match &source {
                    Source::Directory(directory) => Some(directory.clone()),
                    _ => None,
                };
                Err(SpaceError::Unknown {
                    name,
                    available: registry.spaces.keys().cloned().collect(),
                    binding,
                })
            }
        }
    }
}

/// Validate a space name against the canonical slug:
/// `[a-z0-9][a-z0-9-_]*`. Names become directory names under
/// `spaces/`, so the alphabet stays conservative.
pub fn validate_name(name: &str) -> Result<(), SpaceError> {
    let mut chars = name.chars();
    let head_ok = chars
        .next()
        .is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit());
    let tail_ok =
        chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_');
    if head_ok && tail_ok {
        Ok(())
    } else {
        Err(SpaceError::InvalidName(name.to_owned()))
    }
}

/// Derive a valid registry name from a free-form display label.
///
/// Display labels are authored where no slug rule applies — the web
/// UI's "Space name" editable, an invite link's `name` parameter, the
/// worker's own `Untitled` / `Untitled 2` default — so a label reaches
/// the CLI in a shape [`validate_name`] rejects. The label names the
/// space; this names the *local* handle for it, and the two are
/// deliberately independent: nothing here renames the space.
///
/// `taken` reports the names already spoken for. Callers decide what
/// that means: the registry alone, or the registry plus an occupied
/// canonical site directory.
///
/// The result always satisfies [`validate_name`]: ASCII-lowercased,
/// runs outside `[a-z0-9_]` collapsed to `-`, leading non-alphanumerics
/// trimmed, and `space` when nothing survives (a label that is entirely
/// non-ASCII, say). Collisions take the first free `-2`, `-3`, … suffix.
pub fn derive_name(display_name: &str, taken: impl Fn(&str) -> bool) -> String {
    let lowered = display_name.to_ascii_lowercase();
    let stem = lowered
        .split(|c: char| !c.is_ascii_lowercase() && !c.is_ascii_digit() && c != '_')
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("-");
    let stem = stem.trim_start_matches(|c: char| !c.is_ascii_alphanumeric());
    let stem = if stem.is_empty() { "space" } else { stem };
    let mut name = stem.to_owned();
    let mut suffix = 2;
    while taken(&name) {
        name = format!("{stem}-{suffix}");
        suffix += 1;
    }
    name
}

/// Canonicalize a path for use as a binding key, falling back to
/// the path as given when the filesystem refuses (most often: the
/// directory has been deleted). A key that cannot be canonicalized
/// simply never matches a canonicalized cwd, which is the right
/// outcome for a directory that no longer exists — the binding
/// tier is skipped and resolution falls through.
fn canonical(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_path_buf())
}

/// The nearest binding at or above `cwd`: start at the directory
/// itself and climb to the root, taking the first hit, so a nested
/// directory overrides its parent.
fn directory_binding(registry: &Registry, cwd: &Path) -> Option<(PathBuf, String)> {
    if registry.bindings.is_empty() {
        return None;
    }
    let cwd = canonical(cwd);
    cwd.ancestors().find_map(|dir| {
        registry
            .bindings
            .get_key_value(dir)
            .map(|(path, name)| (path.clone(), name.clone()))
    })
}

/// Outcome of [`create`]: the registered space and the DID of the
/// repository backing it.
#[derive(Debug, Clone)]
pub struct CreateOutcome {
    /// Registry name.
    pub name: String,
    /// Absolute site directory.
    pub site: PathBuf,
    /// The site repository's DID.
    pub did: String,
    /// Whether site data was already at the target and got adopted
    /// rather than created.
    ///
    /// Adoption is the point of `--site`, but it also happens
    /// silently at the canonical path after `tonk space rm
    /// --keep-data` — the same name picks its old data back up. That
    /// is usually what someone wants and never what they expect, so
    /// the caller says which one happened.
    pub adopted: bool,
}

/// What [`remove`] should do with the space's site data.
///
/// Explicit rather than a `bool` because the two arms are not
/// variations on one operation: deleting is irreversible and
/// keeping leaves data behind that no registry entry names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Data {
    /// Delete the site directory from disk.
    Delete,
    /// Leave the site directory where it is. The data then belongs
    /// to no registered space — see [`SpaceStore::orphaned_sites`].
    Keep,
}

/// What happened to the site directory during [`remove`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Deletion {
    /// The directory was deleted.
    Deleted,
    /// [`Data::Delete`] was asked for but nothing was there — the
    /// registry named a directory that had already been removed by
    /// hand. Distinguished from `Deleted` so output can say the
    /// data was already gone rather than claim to have destroyed it.
    AlreadyGone,
    /// [`Data::Keep`]: the directory is still on disk.
    Kept,
}

/// Outcome of [`remove`].
#[derive(Debug, Clone)]
pub struct RemoveOutcome {
    /// The removed registry name.
    pub name: String,
    /// Where the site lived (still lives, when `data` is
    /// [`Deletion::Kept`]).
    pub site: PathBuf,
    /// What became of the site directory.
    pub data: Deletion,
    /// Directories that were bound to this space and are no longer
    /// bound to anything.
    pub unbound: Vec<PathBuf>,
}

/// Rows for `tonk space` plus the resolved active selection
/// (None when nothing resolves — empty registry or dangling name).
#[derive(Debug, Clone)]
pub struct Listing {
    /// `(name, site)` per registered space, in name order.
    pub rows: Vec<(String, PathBuf)>,
    /// `(directory, space)` per binding, in path order.
    pub bindings: Vec<(PathBuf, String)>,
    /// The space a bare command would hit right now, with source.
    pub active: Option<Resolved>,
    /// Site data under `spaces/` that no entry names. See
    /// [`SpaceStore::orphaned_sites`].
    pub orphans: Vec<PathBuf>,
}

/// Register an already-mounted canonical site without binding any directory.
///
/// The registry is loaded and saved under one exclusive guard so a concurrent
/// name claim is never silently overwritten.
pub fn register_existing_unbound(
    store: &SpaceStore,
    name: &str,
    site: &Path,
) -> Result<(), SpaceError> {
    validate_name(name)?;
    let site = canonical_existing_site(site)?;
    let canonical_site = store.canonical_site(name).canonicalize().map_err(|error| {
        SpaceError::Io(format!(
            "account space is not mounted at canonical site {}: {error}",
            store.canonical_site(name).display()
        ))
    })?;
    if site != canonical_site {
        return Err(SpaceError::Io(format!(
            "account space must be mounted at canonical site {}",
            canonical_site.display()
        )));
    }
    register_existing(store, name, site, None)
}

/// Register an already-mounted site and bind one directory in the same
/// registry transaction.
///
/// Unlike account-space pulls, invite claims may learn their display name only
/// after mounting, so their storage directory need not match that name.
pub fn register_existing_bound(
    store: &SpaceStore,
    name: &str,
    site: &Path,
    directory: &Path,
) -> Result<(), SpaceError> {
    validate_name(name)?;
    let site = canonical_existing_site(site)?;
    register_existing(store, name, site, Some(directory))
}

/// Atomically register scoped connection credentials and an optional directory.
///
/// An exact replay is harmless. Occupied names, paths or directory bindings
/// cannot replace another connection, legacy authority, or unsynced local work.
/// The importer must durably publish and verify the site and credentials first.
pub fn register_connection_bound(
    store: &SpaceStore,
    name: &str,
    site: &Path,
    directory: Option<&Path>,
    connection: crate::connections::ConnectionBinding,
) -> Result<(), SpaceError> {
    validate_name(name)?;
    let guard = store.write_guard()?;
    let mut registry = guard.load()?;
    let site = canonical_existing_site(site)?;
    let directory = directory
        .map(|directory| {
            directory.canonicalize().map_err(|error| {
                SpaceError::Io(format!(
                    "could not canonicalize binding directory {}: {error}",
                    directory.display()
                ))
            })
        })
        .transpose()?;
    if let Some(directory) = &directory
        && let Some(previous) = registry.bindings.get(directory)
        && previous != name
    {
        return Err(SpaceError::Io(format!(
            "directory {} is already bound to space '{previous}'",
            directory.display()
        )));
    }
    let entry = SpaceEntry {
        site: site.clone(),
        connection: Some(connection),
    };
    if let Some(existing) = registry.spaces.get(name) {
        if existing != &entry {
            // An older registry writer can drop the additive connection field.
            // Restore only the verified caller's binding at the same marked site.
            let repair = existing.connection.is_none()
                && canonical(&existing.site) == site
                && crate::connections::binding_at(&site)
                    .map_err(|error| SpaceError::Io(error.to_string()))?
                    .as_ref()
                    == entry.connection.as_ref();
            if !repair {
                return Err(SpaceError::Exists(name.to_owned()));
            }
            registry.spaces.insert(name.to_owned(), entry);
        }
    } else {
        if let Some((alias, _)) = registry
            .spaces
            .iter()
            .find(|(_, entry)| canonical(&entry.site) == site)
        {
            return Err(SpaceError::Io(format!(
                "connection directory is already registered as '{alias}'"
            )));
        }
        registry.spaces.insert(name.to_owned(), entry);
    }
    if let Some(directory) = directory {
        registry.bindings.insert(directory, name.to_owned());
    }
    guard.save(&registry)
}

fn register_existing(
    store: &SpaceStore,
    name: &str,
    site: PathBuf,
    binding_directory: Option<&Path>,
) -> Result<(), SpaceError> {
    let guard = store.write_guard()?;
    let mut registry = guard.load()?;
    if registry.spaces.contains_key(name) {
        return Err(SpaceError::Exists(name.to_owned()));
    }
    let binding_directory = binding_directory.map(canonical);
    if let Some(directory) = &binding_directory
        && let Some(previous) = registry.bindings.get(directory)
        && previous != name
    {
        return Err(SpaceError::Io(format!(
            "directory {} is already bound to space '{previous}'",
            directory.display()
        )));
    }
    registry
        .spaces
        .insert(name.to_owned(), SpaceEntry::at(site));
    if let Some(directory) = binding_directory {
        registry.bindings.insert(directory, name.to_owned());
    }
    guard.save(&registry)
}

fn canonical_existing_site(site: &Path) -> Result<PathBuf, SpaceError> {
    site.canonicalize().map_err(|error| {
        SpaceError::Io(format!(
            "could not canonicalize {}: {error}",
            site.display()
        ))
    })
}

/// Create (or adopt) a space: initialize the site, register the name,
/// and optionally bind a directory to it. The site lands in the
/// store's canonical `spaces/<name>/` unless `site_override` names
/// another directory; because [`crate::site::TonkSite::init_at_with`]
/// is idempotent, an override pointing at existing site storage adopts it.
pub async fn create(
    store: &SpaceStore,
    name: &str,
    site_override: Option<&Path>,
    binding_directory: Option<&Path>,
    config: crate::site::SiteConfig,
) -> Result<CreateOutcome, SpaceError> {
    validate_name(name)?;
    let target = site_override
        .map(Path::to_path_buf)
        .unwrap_or_else(|| store.canonical_site(name));
    let _creation = creation_guard(store)?;
    {
        let guard = store.write_guard()?;
        if guard.load()?.spaces.contains_key(name) {
            return Err(SpaceError::Exists(name.to_owned()));
        }
    }

    // Asked before init, which is idempotent and so cannot tell us
    // afterwards whether it created or adopted.
    let adopted = crate::site::has_site_data(&target);
    let site = crate::site::TonkSite::init_at_with(&target, config)
        .await
        .map_err(|e| SpaceError::Init(format!("{e:#}")))?;

    // A fresh CLI space must carry the same self-identifying row the worker's
    // create path writes. Invite validation uses this fact to distinguish a
    // usable repository from an arbitrary branch that happens to have data.
    // Adoption preserves the existing repository's name instead of treating
    // the local registry alias as a rename request.
    if !adopted {
        let _turn = site
            .active_turn()
            .await
            .map_err(|e| SpaceError::Init(format!("{e:#}")))?;
        site.branch()
            .await
            .map_err(|e| SpaceError::Init(format!("failed to open main branch: {e}")))?
            .handle()
            .transact(|transaction| {
                std::future::ready(Ok::<_, dialog_repository::CommitError>(transaction.assert(
                    RepositoryName {
                        this: site.repository.did().this(),
                        name: tonk_schema::domain::repo::Name(name.to_owned()),
                    },
                )))
            })
            .perform(&site.operator)
            .await
            .map_err(|e| SpaceError::Init(format!("failed to stamp repository identity: {e}")))?;
    }

    let outcome = CreateOutcome {
        name: name.to_owned(),
        site: site.root.clone(),
        did: site.repository.did().to_string(),
        adopted,
    };
    let guard = store.write_guard()?;
    let mut registry = guard.load()?;
    if registry.spaces.contains_key(name) {
        // Another registry writer claimed the alias while initialization ran.
        // Retain the initialized data so the caller can adopt it explicitly.
        return Err(SpaceError::Exists(name.to_owned()));
    }
    registry
        .spaces
        .insert(name.to_owned(), SpaceEntry::at(outcome.site.clone()));
    if let Some(directory) = binding_directory {
        registry
            .bindings
            .insert(canonical(directory), name.to_owned());
    }
    guard.save(&registry)?;
    Ok(outcome)
}

/// Serialize all site initialization for one store without retaining the
/// registry lock across account setup or other nested registry mutations.
fn creation_guard(store: &SpaceStore) -> Result<File, SpaceError> {
    std::fs::create_dir_all(store.root()).map_err(|error| {
        SpaceError::Io(format!(
            "could not create space state directory {}: {error}",
            store.root().display()
        ))
    })?;
    let path = store.root().join(CREATION_LOCK_FILE);
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(&path)
        .map_err(|error| {
            SpaceError::Io(format!(
                "could not open space creation lock {}: {error}",
                path.display()
            ))
        })?;
    crate::invocation::lock(&lock, true).map_err(|error| {
        SpaceError::Io(format!(
            "could not acquire space creation lock {}: {error}",
            path.display()
        ))
    })?;
    Ok(lock)
}

/// Outcome of [`transplant`].
#[derive(Debug, Clone)]
pub struct TransplantOutcome {
    /// The registered name, unchanged by the transplant.
    pub name: String,
    /// Absolute path of the (re-rooted) site directory.
    pub site: PathBuf,
    /// The subject the history was adopted from.
    pub origin: String,
    /// The fresh subject DID.
    pub did: String,
    /// Where the pre-transplant copy of the site was kept, unless the
    /// transplant ran in place.
    pub backup: Option<PathBuf>,
}

/// Re-root a registered space under a freshly minted subject, keeping
/// its data and history in place — the recovery when the space's keys
/// are lost, or the retirement of a subject on purpose.
///
/// The registry entry is untouched: the name still points at the same
/// site directory, whose identity file is what changed. By default the
/// whole site is first copied aside to `<site>.pre-transplant` so the
/// origin-keyed store survives as a fallback; `in_place` skips the
/// copy.
pub async fn transplant(
    store: &SpaceStore,
    name: &str,
    in_place: bool,
    config: crate::site::SiteConfig,
) -> Result<TransplantOutcome, SpaceError> {
    let resolved = store.resolve(Some(name), None, None)?;
    crate::site::admit(&resolved.site)
        .await
        .map_err(|e| SpaceError::Transplant(format!("{e:#}")))?;
    let backup = if in_place {
        None
    } else {
        let backup = backup_path(&resolved.site);
        if backup.exists() {
            return Err(SpaceError::Transplant(format!(
                "a pre-transplant copy already exists at {}; move it aside or pass --in-place",
                backup.display()
            )));
        }
        crate::migrate::copy_dir_recursive(&resolved.site, &backup)
            .map_err(|e| SpaceError::Transplant(format!("failed to copy the site aside: {e:#}")))?;
        Some(backup)
    };
    let transplanted = crate::site::transplant_at_with(&resolved.site, name, config)
        .await
        .map_err(|e| SpaceError::Transplant(format!("{e:#}")))?;
    Ok(TransplantOutcome {
        name: name.to_owned(),
        site: resolved.site,
        did: transplanted.site.repository.did().to_string(),
        origin: transplanted.origin,
        backup,
    })
}

/// The sibling directory a transplant copies the origin-keyed site to.
fn backup_path(site: &Path) -> PathBuf {
    let mut file_name = site
        .file_name()
        .map(std::ffi::OsStr::to_os_string)
        .unwrap_or_default();
    file_name.push(".pre-transplant");
    site.with_file_name(file_name)
}

/// Outcome of [`bind`].
#[derive(Debug, Clone)]
pub struct BindOutcome {
    /// The canonicalized directory now bound.
    pub directory: PathBuf,
    /// The space it resolves to.
    pub name: String,
    /// The space it was bound to before, when it was already bound.
    pub previous: Option<String>,
}

/// Outcome of [`unbind`].
#[derive(Debug, Clone)]
pub struct UnbindOutcome {
    /// The directory that is no longer bound.
    pub directory: PathBuf,
    /// The space it used to resolve to.
    pub name: String,
}

/// Bind `directory` to `name`.
/// Rebinding an already-bound directory overwrites and reports
/// what it replaced: unlike `space new`, nothing is destroyed, so
/// there is no reason to demand an unbind first.
pub fn bind(store: &SpaceStore, name: &str, directory: &Path) -> Result<BindOutcome, SpaceError> {
    let guard = store.write_guard()?;
    let mut registry = guard.load()?;
    if !registry.spaces.contains_key(name) {
        return Err(SpaceError::Unknown {
            name: name.to_owned(),
            available: registry.spaces.keys().cloned().collect(),
            binding: None,
        });
    }
    let directory = canonical(directory);
    let previous = registry.bindings.insert(directory.clone(), name.to_owned());
    guard.save(&registry)?;
    Ok(BindOutcome {
        directory,
        name: name.to_owned(),
        previous,
    })
}

/// Unbind `directory`. Exact match only — see
/// [`SpaceError::NotBound`].
pub fn unbind(store: &SpaceStore, directory: &Path) -> Result<UnbindOutcome, SpaceError> {
    let guard = store.write_guard()?;
    let mut registry = guard.load()?;
    let key = canonical(directory);
    let Some(name) = registry.bindings.remove(&key) else {
        return Err(SpaceError::NotBound {
            directory: key.clone(),
            // The exact lookup just missed, so any hit here is a
            // strict ancestor.
            ancestor: directory_binding(&registry, &key),
        });
    };
    guard.save(&registry)?;
    Ok(UnbindOutcome {
        directory: key,
        name,
    })
}

/// Everything `tonk space` needs in one read: the rows plus
/// what a bare command would currently resolve to (honouring the
/// same `flag`/`env` precedence, so `tonk --space x space`
/// marks `x`).
pub fn listing(
    store: &SpaceStore,
    flag: Option<&str>,
    env: Option<&str>,
    cwd: Option<&Path>,
) -> Result<Listing, SpaceError> {
    let registry = store.load()?;
    let rows = registry
        .spaces
        .iter()
        .map(|(name, entry)| (name.clone(), entry.site.clone()))
        .collect();
    let bindings = registry
        .bindings
        .iter()
        .map(|(directory, name)| (directory.clone(), name.clone()))
        .collect();
    Ok(Listing {
        rows,
        bindings,
        active: store.resolve(flag, env, cwd).ok(),
        orphans: store.orphaned_sites(&registry),
    })
}

/// Remove `name` from the registry, deleting its site data or
/// leaving it behind per `data`.
///
/// The data is deleted *before* the registry is saved. The reverse
/// order looks more cautious and is worse: a delete that fails after
/// the entry is already gone leaves data on disk that nothing names,
/// which is precisely the state that later blocks `tonk join` and
/// `tonk account space pull` on the same name. Deleting first means a
/// failure leaves the space fully registered and the command safe to
/// retry.
///
/// The residual risk runs the other way — data deleted, registry save
/// fails — and is benign: the entry points at an empty path, `tonk
/// space` shows it, and re-running `rm` clears it.
pub fn remove(store: &SpaceStore, name: &str, data: Data) -> Result<RemoveOutcome, SpaceError> {
    let guard = store.write_guard()?;
    let mut registry = guard.load()?;
    let Some(entry) = registry.spaces.remove(name) else {
        return Err(SpaceError::Unknown {
            name: name.to_owned(),
            available: registry.spaces.keys().cloned().collect(),
            binding: None,
        });
    };
    // A binding naming an unregistered space would resolve to a
    // bare "unknown space" on the next command, so drop them with the
    // entry.
    let unbound: Vec<PathBuf> = registry
        .bindings
        .iter()
        .filter(|(_, space)| space.as_str() == name)
        .map(|(directory, _)| directory.clone())
        .collect();
    for directory in &unbound {
        registry.bindings.remove(directory);
    }

    let deletion = match data {
        Data::Keep => Deletion::Kept,
        Data::Delete => match std::fs::remove_dir_all(&entry.site) {
            Ok(()) => Deletion::Deleted,
            // The registry outlived the directory. Nothing to
            // destroy and nothing to warn about beyond saying so:
            // dropping the entry is still the right outcome.
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Deletion::AlreadyGone,
            Err(e) => {
                return Err(SpaceError::Io(format!(
                    "could not delete {}: {e}; space '{name}' is still registered",
                    entry.site.display()
                )));
            }
        },
    };
    guard.save(&registry)?;

    Ok(RemoveOutcome {
        name: name.to_owned(),
        site: entry.site,
        data: deletion,
        unbound,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store() -> (tempfile::TempDir, SpaceStore) {
        let tmp = tempfile::tempdir().expect("tempdir");
        let store = SpaceStore::at(tmp.path());
        (tmp, store)
    }

    fn registry_with(names: &[(&str, &str)], current: Option<&str>) -> Registry {
        Registry {
            legacy_current: current.map(str::to_owned),
            spaces: names
                .iter()
                .map(|(name, site)| ((*name).to_owned(), SpaceEntry::at(PathBuf::from(site))))
                .collect(),
            bindings: BTreeMap::new(),
            account: None,
            extra: serde_json::Map::new(),
        }
    }

    mod loading_and_saving {
        use super::*;

        fn assert_waits_for_registry_lock<T: Send + 'static>(
            directory: &Path,
            operation: impl FnOnce() -> Result<T, SpaceError> + Send + 'static,
        ) {
            let lock = std::fs::OpenOptions::new()
                .create(true)
                .truncate(false)
                .read(true)
                .write(true)
                .open(directory.join("spaces.lock"))
                .expect("open registry lock");
            lock.lock().expect("hold registry lock");
            let (sent, received) = std::sync::mpsc::channel();
            let writer = std::thread::spawn(move || {
                sent.send(operation()).expect("send mutation result");
            });

            assert!(
                matches!(
                    received.recv_timeout(std::time::Duration::from_millis(100)),
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout)
                ),
                "registry mutation ignored the cross-process lock"
            );

            drop(lock);
            received
                .recv_timeout(std::time::Duration::from_secs(2))
                .expect("writer resumed after unlock")
                .expect("mutation succeeded");
            writer.join().expect("writer thread");
        }

        #[test]
        fn it_treats_a_missing_registry_as_empty() {
            let (tmp, store) = store();
            let registry = store.load().expect("load");
            assert_eq!(registry, Registry::default());
            assert!(
                !tmp.path().join(REGISTRY_LOCK_FILE).exists(),
                "a read-only load must not create a mutation lock"
            );
        }

        #[test]
        fn it_keeps_account_storage_outside_spaces_and_the_registry() {
            let (tmp, store) = store();
            assert_eq!(store.account_dir(), tmp.path().join("account"));
            assert_ne!(store.account_dir(), store.canonical_site("account"));
            assert!(store.load().unwrap().spaces.is_empty());
        }

        #[test]
        fn it_round_trips_the_registry() {
            let (_tmp, store) = store();
            let registry = registry_with(&[("garden", "/tmp/garden")], None);
            store.save(&registry).expect("save");
            assert_eq!(store.load().expect("load"), registry);
        }

        #[test]
        fn it_errors_on_a_corrupt_registry_instead_of_recreating() {
            let (_tmp, store) = store();
            std::fs::create_dir_all(store.registry_path().parent().unwrap()).unwrap();
            std::fs::write(store.registry_path(), "not json").unwrap();
            let err = store.load().expect_err("corrupt must not load");
            assert!(matches!(err, SpaceError::Corrupt { .. }), "{err}");
            // Still corrupt afterwards — load must not have healed it.
            assert_eq!(
                std::fs::read_to_string(store.registry_path()).unwrap(),
                "not json"
            );
        }

        #[test]
        fn it_leaves_no_temp_file_behind_after_save() {
            let (_tmp, store) = store();
            store.save(&Registry::default()).expect("save");
            let leftovers: Vec<_> = std::fs::read_dir(store.registry_path().parent().unwrap())
                .unwrap()
                .map(|e| e.unwrap().file_name())
                .filter(|n| n.to_string_lossy().ends_with(".tmp"))
                .collect();
            assert!(leftovers.is_empty(), "{leftovers:?}");
        }

        #[test]
        fn it_does_not_reuse_another_writers_temp_file() {
            let (tmp, store) = store();
            let other_writer = tmp.path().join("spaces.json.tmp");
            std::fs::write(&other_writer, "another writer's bytes")
                .expect("seed another writer's temp file");

            store.save(&Registry::default()).expect("save registry");

            assert_eq!(
                std::fs::read_to_string(other_writer).expect("other temp survives"),
                "another writer's bytes"
            );
            assert_eq!(store.load().expect("load"), Registry::default());
        }

        #[test]
        fn it_waits_for_the_registry_lock_before_mutating() {
            let (tmp, store) = store();
            store
                .save(&registry_with(&[("garden", "/tmp/garden")], None))
                .expect("seed registry");
            let project = tmp.path().join("project");
            std::fs::create_dir(&project).expect("project directory");

            // This is the same OS-visible seam a second `tonk` process sees.
            // Holding it must stop the whole load/modify/save transaction,
            // rather than merely serializing the final rename.
            let lock = std::fs::OpenOptions::new()
                .create(true)
                .truncate(false)
                .read(true)
                .write(true)
                .open(tmp.path().join("spaces.lock"))
                .expect("open registry lock");
            lock.lock().expect("hold registry lock");

            let (sent, received) = std::sync::mpsc::channel();
            let writer = std::thread::spawn(move || {
                sent.send(bind(&store, "garden", &project))
                    .expect("send bind result");
            });

            assert!(
                matches!(
                    received.recv_timeout(std::time::Duration::from_millis(100)),
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout)
                ),
                "registry mutation ignored the cross-process lock"
            );

            drop(lock);
            received
                .recv_timeout(std::time::Duration::from_secs(2))
                .expect("writer resumed after unlock")
                .expect("bind succeeded");
            writer.join().expect("writer thread");
        }

        #[test]
        fn it_changes_nothing_when_the_registry_lock_cannot_open() {
            let (tmp, store) = store();
            store
                .save(&registry_with(&[("garden", "/tmp/garden")], None))
                .expect("seed registry");
            let project = tmp.path().join("project");
            std::fs::create_dir(&project).expect("project directory");
            let lock_path = tmp.path().join(REGISTRY_LOCK_FILE);
            std::fs::remove_file(&lock_path).expect("remove seed lock file");
            std::fs::create_dir(&lock_path).expect("make lock path unopenable as a file");
            let before = std::fs::read(store.registry_path()).expect("registry before failure");

            let error = bind(&store, "garden", &project).expect_err("lock open must fail");

            assert!(error.to_string().contains("registry lock"), "{error}");
            assert_eq!(
                std::fs::read(store.registry_path()).expect("registry after failure"),
                before
            );
        }

        #[test]
        fn it_waits_for_the_registry_lock_before_switching_accounts() {
            let (tmp, store) = store();
            store.save(&Registry::default()).expect("seed registry");
            let lock = std::fs::OpenOptions::new()
                .create(true)
                .truncate(false)
                .read(true)
                .write(true)
                .open(tmp.path().join("spaces.lock"))
                .expect("open registry lock");
            lock.lock().expect("hold registry lock");

            let (sent, received) = std::sync::mpsc::channel();
            let writer = std::thread::spawn(move || {
                sent.send(store.set_account(Some(AccountRecord::new("did:key:account"))))
                    .expect("send account result");
            });

            assert!(
                matches!(
                    received.recv_timeout(std::time::Duration::from_millis(100)),
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout)
                ),
                "account mutation ignored the cross-process lock"
            );

            drop(lock);
            received
                .recv_timeout(std::time::Duration::from_secs(2))
                .expect("writer resumed after unlock")
                .expect("account switch succeeded");
            writer.join().expect("writer thread");
        }

        #[test]
        fn it_waits_for_the_registry_lock_before_registering_a_mounted_space() {
            let (tmp, store) = store();
            let site = store.canonical_site("garden");
            std::fs::create_dir_all(&site).expect("canonical site");
            let directory = tmp.path().to_path_buf();

            assert_waits_for_registry_lock(&directory, move || {
                register_existing_unbound(&store, "garden", &site)
            });
        }

        #[test]
        fn it_registers_and_binds_a_claim_before_its_name_is_known() {
            let (tmp, store) = store();
            let site = store.canonical_site("connection-123");
            std::fs::create_dir_all(&site).expect("claimed site");
            let directory = tmp.path().join("project");
            std::fs::create_dir(&directory).expect("project directory");

            register_existing_bound(&store, "garden", &site, &directory)
                .expect("register claimed site");

            let registry = store.load().expect("load registry");
            assert_eq!(
                registry.spaces["garden"].site,
                site.canonicalize().expect("canonical site")
            );
            assert_eq!(
                registry.bindings[&directory.canonicalize().expect("canonical directory")],
                "garden"
            );
        }

        #[test]
        fn it_waits_for_the_registry_lock_before_unbinding() {
            let (tmp, store) = store();
            let project = tmp.path().join("project");
            std::fs::create_dir(&project).expect("project directory");
            let mut registry = registry_with(&[("garden", "/tmp/garden")], None);
            registry.bindings.insert(
                project.canonicalize().expect("canonical project"),
                "garden".into(),
            );
            store.save(&registry).expect("seed registry");
            let directory = tmp.path().to_path_buf();

            assert_waits_for_registry_lock(&directory, move || unbind(&store, &project));
        }

        #[test]
        fn it_waits_for_the_registry_lock_before_removing() {
            let (tmp, store) = store();
            store
                .save(&registry_with(&[("garden", "/tmp/garden")], None))
                .expect("seed registry");
            let directory = tmp.path().to_path_buf();

            assert_waits_for_registry_lock(&directory, move || {
                remove(&store, "garden", Data::Keep)
            });
        }

        #[dialog_common::test]
        fn it_preserves_a_field_it_does_not_recognise_across_a_save() {
            let (_tmp, store) = store();
            std::fs::create_dir_all(store.registry_path().parent().unwrap()).unwrap();
            std::fs::write(
                store.registry_path(),
                r#"{
                    "current": "garden",
                    "spaces": { "garden": { "site": "/tmp/garden" } },
                    "futureField": { "some": "value" }
                }"#,
            )
            .unwrap();

            let registry = store.load().expect("load");
            assert_eq!(registry.legacy_current.as_deref(), Some("garden"));
            assert_eq!(
                registry.spaces.get("garden").map(|e| &e.site),
                Some(&PathBuf::from("/tmp/garden"))
            );

            // Unknown fields still round-trip, while the obsolete
            // global selection is deliberately dropped.
            store.save(&registry).expect("save");

            let reloaded: serde_json::Value =
                serde_json::from_str(&std::fs::read_to_string(store.registry_path()).unwrap())
                    .expect("parse");
            assert_eq!(reloaded["futureField"]["some"], "value");
            assert!(reloaded.get("current").is_none());
            assert_eq!(reloaded["spaces"]["garden"]["site"], "/tmp/garden");
        }

        #[dialog_common::test]
        fn it_migrates_attachments_and_drops_the_global_selection() {
            let (_tmp, store) = store();
            std::fs::create_dir_all(store.registry_path().parent().unwrap()).unwrap();
            std::fs::write(
                store.registry_path(),
                r#"{
                    "current": "garden",
                    "attachments": { "/project": "garden" },
                    "spaces": { "garden": { "site": "/tmp/garden" } }
                }"#,
            )
            .unwrap();

            let registry = store.load().expect("load");
            assert_eq!(
                registry.bindings.get(Path::new("/project")),
                Some(&"garden".to_owned())
            );
            store.save(&registry).expect("save");

            let value: serde_json::Value =
                serde_json::from_str(&std::fs::read_to_string(store.registry_path()).unwrap())
                    .expect("parse");
            assert!(value.get("current").is_none(), "{value}");
            assert!(value.get("attachments").is_none(), "{value}");
            assert_eq!(value["bindings"]["/project"], "garden");
        }

        #[dialog_common::test]
        fn it_serializes_without_an_extra_or_bindings_key_when_neither_is_used() {
            let (_tmp, store) = store();
            let registry = registry_with(&[("garden", "/tmp/garden")], None);
            store.save(&registry).expect("save");

            let text = std::fs::read_to_string(store.registry_path()).unwrap();
            let value: serde_json::Value = serde_json::from_str(&text).expect("parse");
            let object = value.as_object().expect("object");
            assert!(!object.contains_key("bindings"), "{text}");
            for key in object.keys() {
                assert!(
                    matches!(key.as_str(), "spaces"),
                    "unexpected key {key}: {text}"
                );
            }
        }
    }

    mod adopting_the_pre_rename_layout {
        use super::*;

        /// Build the registry and site layout a pre-rename `tonk` left behind.
        fn legacy_store(names: &[&str]) -> (tempfile::TempDir, SpaceStore) {
            let (tmp, store) = store();
            let root = tmp.path().join("spots");
            let mut spots = serde_json::Map::new();
            for name in names {
                std::fs::create_dir_all(root.join(name)).unwrap();
                std::fs::write(root.join(name).join("marker"), name).unwrap();
                spots.insert(
                    (*name).to_owned(),
                    serde_json::json!({ "site": root.join(name) }),
                );
            }
            std::fs::write(
                tmp.path().join("spots.json"),
                serde_json::to_string_pretty(&serde_json::json!({ "spots": spots })).unwrap(),
            )
            .unwrap();
            (tmp, store)
        }

        #[dialog_common::test]
        fn it_reads_spaces_from_the_legacy_registry_key() {
            let (_tmp, store) = legacy_store(&["garden", "work"]);
            let registry = store.load().expect("load");
            assert_eq!(
                registry.spaces.keys().collect::<Vec<_>>(),
                vec!["garden", "work"]
            );
        }

        #[dialog_common::test]
        fn it_moves_canonical_site_data_under_the_new_root() {
            let (tmp, store) = legacy_store(&["garden"]);
            store.load().expect("load");

            assert!(!tmp.path().join("spots").exists());
            assert_eq!(
                std::fs::read_to_string(store.canonical_site("garden").join("marker")).unwrap(),
                "garden"
            );
        }

        #[dialog_common::test]
        fn it_rewrites_entry_paths_that_pointed_into_the_old_root() {
            let (_tmp, store) = legacy_store(&["garden"]);
            let registry = store.load().expect("load");
            assert_eq!(
                registry.spaces.get("garden").map(|entry| &entry.site),
                Some(&store.canonical_site("garden"))
            );
        }

        /// A `--site` elsewhere was never under the store's own root, so
        /// the prefix rewrite must leave it exactly where it is.
        #[dialog_common::test]
        fn it_leaves_a_site_outside_the_old_root_alone() {
            let (tmp, store) = store();
            let elsewhere = tmp.path().join("project").join(".tonk");
            std::fs::create_dir_all(&elsewhere).unwrap();
            std::fs::write(
                tmp.path().join("spots.json"),
                serde_json::to_string_pretty(&serde_json::json!({
                    "spots": { "proj": { "site": elsewhere } }
                }))
                .unwrap(),
            )
            .unwrap();

            let registry = store.load().expect("load");
            assert_eq!(
                registry.spaces.get("proj").map(|entry| &entry.site),
                Some(&elsewhere)
            );
        }

        #[dialog_common::test]
        fn it_carries_the_account_slot_and_bindings_across_but_drops_entry_ownership() {
            let (tmp, store) = store();
            let bound = tmp.path().join("work");
            std::fs::create_dir_all(&bound).unwrap();
            std::fs::write(
                tmp.path().join("spots.json"),
                serde_json::to_string_pretty(&serde_json::json!({
                    "spots": { "garden": { "site": "/tmp/garden", "account": "did:key:owner" } },
                    "bindings": { bound.to_str().unwrap(): "garden" },
                    "account": { "root": "did:key:root" }
                }))
                .unwrap(),
            )
            .unwrap();

            let registry = store.load().expect("load");
            assert_eq!(
                registry.account.as_ref().map(|a| a.root.as_str()),
                Some("did:key:root")
            );
            assert_eq!(
                registry.bindings.get(&bound).map(String::as_str),
                Some("garden")
            );
            let written: serde_json::Value = serde_json::from_str(
                &std::fs::read_to_string(store.registry_path()).expect("read converted registry"),
            )
            .expect("parse converted registry");
            assert!(
                written["spaces"]["garden"].get("account").is_none(),
                "ownership comes from the roster, not a registry tag: {written}"
            );
        }

        #[dialog_common::test]
        fn it_writes_the_converted_registry_under_the_new_name_and_key() {
            let (tmp, store) = legacy_store(&["garden"]);
            store.load().expect("load");

            assert!(!tmp.path().join("spots.json").exists());
            let written: serde_json::Value =
                serde_json::from_str(&std::fs::read_to_string(store.registry_path()).unwrap())
                    .expect("parse");
            assert!(written.get("spots").is_none(), "{written}");
            assert!(written["spaces"]["garden"].is_object(), "{written}");
        }

        /// The conversion is only ever reached with no `spaces.json`, so
        /// a second run must be a plain read that touches nothing.
        #[dialog_common::test]
        fn it_converges_when_run_twice() {
            let (tmp, store) = legacy_store(&["garden"]);
            let first = store.load().expect("first load");
            let second = store.load().expect("second load");
            assert_eq!(first, second);
            assert!(!tmp.path().join("spots").exists());
        }

        /// Interrupted between the directory move and the registry write: the
        /// old root is gone while the legacy registry still names it. The
        /// rewrite is a prefix substitution that never consults the filesystem,
        /// so the re-run still lands on the right paths.
        #[dialog_common::test]
        fn it_recovers_when_the_move_landed_but_the_registry_write_did_not() {
            let (tmp, store) = legacy_store(&["garden"]);
            std::fs::rename(tmp.path().join("spots"), tmp.path().join("spaces")).unwrap();

            let registry = store.load().expect("load");
            assert_eq!(
                registry.spaces.get("garden").map(|entry| &entry.site),
                Some(&store.canonical_site("garden"))
            );
        }

        #[dialog_common::test]
        fn it_refuses_to_guess_when_both_site_roots_exist() {
            let (tmp, store) = legacy_store(&["garden"]);
            std::fs::create_dir_all(tmp.path().join("spaces").join("other")).unwrap();

            let error = store.load().expect_err("conflicting roots");
            assert!(format!("{error}").contains("both"), "{error}");
            assert!(tmp.path().join("spots").join("garden").exists());
            assert!(tmp.path().join("spaces").join("other").exists());
            assert!(!tmp.path().join("spaces.json").exists());
        }

        #[dialog_common::test]
        fn it_refuses_to_report_an_unparseable_legacy_registry_as_empty() {
            let (tmp, store) = store();
            std::fs::write(tmp.path().join("spots.json"), "{ not json").unwrap();

            let error = store.load().expect_err("corrupt");
            assert!(
                matches!(&error, SpaceError::Corrupt { path, .. } if path.ends_with("spots.json")),
                "{error:?}"
            );
        }

        #[dialog_common::test]
        fn it_ignores_a_legacy_registry_once_the_store_has_been_converted() {
            let (tmp, store) = store();
            store
                .save(&registry_with(&[("garden", "/tmp/garden")], None))
                .expect("save");
            std::fs::write(
                tmp.path().join("spots.json"),
                r#"{ "spots": { "stale": { "site": "/tmp/stale" } } }"#,
            )
            .unwrap();

            let registry = store.load().expect("load");
            assert_eq!(registry.spaces.keys().collect::<Vec<_>>(), vec!["garden"]);
        }

        /// A second process can enter conversion after observing no
        /// `spaces.json`, then lose the race while the first process writes it
        /// and removes the legacy registry. It must read the winner's registry,
        /// not return an empty baseline that a subsequent write can save.
        #[dialog_common::test]
        fn it_rechecks_the_current_registry_when_the_legacy_file_disappears() {
            let (_tmp, store) = store();
            store
                .save(&registry_with(&[("garden", "/tmp/garden")], None))
                .expect("save winner");

            let registry = store
                .adopt_legacy_layout_unlocked()
                .expect("losing converter");
            assert_eq!(registry.spaces.keys().collect::<Vec<_>>(), vec!["garden"]);
        }

        #[cfg(unix)]
        #[dialog_common::test]
        fn it_reads_a_legacy_store_when_the_data_directory_is_read_only() {
            use std::os::unix::fs::PermissionsExt as _;

            let (tmp, store) = legacy_store(&["garden"]);
            let mut writable = std::fs::metadata(tmp.path()).unwrap().permissions();
            let mut read_only = writable.clone();
            read_only.set_mode(0o555);
            std::fs::set_permissions(tmp.path(), read_only).unwrap();

            let loaded = store.load();

            writable.set_mode(0o755);
            std::fs::set_permissions(tmp.path(), writable).unwrap();
            let registry = loaded.expect("read-only legacy store remains readable");
            assert_eq!(registry.spaces.keys().collect::<Vec<_>>(), vec!["garden"]);
            assert!(tmp.path().join("spots.json").exists());
            assert!(!tmp.path().join("spaces.json").exists());
        }
    }

    mod resolving {
        use super::*;

        #[test]
        fn it_prefers_flag_over_env() {
            let (_tmp, store) = store();
            let registry = registry_with(&[("a", "/s/a"), ("b", "/s/b"), ("c", "/s/c")], Some("c"));
            store.save(&registry).expect("save");

            let flag = store.resolve(Some("a"), Some("b"), None).expect("flag");
            assert_eq!(flag.name, "a");
            assert_eq!(flag.source, Source::Flag);

            let env = store.resolve(None, Some("b"), None).expect("env");
            assert_eq!(env.name, "b");
            assert_eq!(env.source, Source::Env);

            let err = store.resolve(None, None, None).expect_err("no binding");
            assert!(matches!(err, SpaceError::NoSelection), "{err}");
        }

        #[test]
        fn it_errors_when_nothing_is_selected() {
            let (_tmp, store) = store();
            store
                .save(&registry_with(&[("a", "/s/a")], None))
                .expect("save");
            let err = store.resolve(None, None, None).expect_err("no selection");
            assert!(matches!(err, SpaceError::NoSelection), "{err}");
        }

        #[test]
        fn it_hints_space_new_when_the_registry_is_empty() {
            let (_tmp, store) = store();
            let err = store.resolve(None, None, None).expect_err("empty");
            assert!(matches!(err, SpaceError::NothingRegistered), "{err}");
            assert!(err.to_string().contains("tonk space new"), "{err}");
        }

        #[test]
        fn it_errors_on_an_unknown_name_listing_available() {
            let (_tmp, store) = store();
            store
                .save(&registry_with(&[("a", "/s/a")], None))
                .expect("save");
            let err = store
                .resolve(Some("nope"), None, None)
                .expect_err("unknown");
            assert!(err.to_string().contains("registered: a"), "{err}");
        }

        /// A registry with two spaces and `/proj` bound to `a`.
        fn bound_registry() -> Registry {
            let mut registry = registry_with(&[("a", "/s/a"), ("b", "/s/b")], None);
            registry
                .bindings
                .insert(PathBuf::from("/proj"), "a".to_owned());
            registry
        }

        #[dialog_common::test]
        fn it_resolves_a_directory_binding() {
            let (_tmp, store) = store();
            store.save(&bound_registry()).expect("save");

            let resolved = store
                .resolve(None, None, Some(Path::new("/proj/sub/deep")))
                .expect("bound");
            assert_eq!(resolved.name, "a");
            assert_eq!(resolved.source, Source::Directory(PathBuf::from("/proj")));
        }

        #[dialog_common::test]
        fn it_takes_the_deepest_binding() {
            let (_tmp, store) = store();
            let mut registry = bound_registry();
            registry
                .bindings
                .insert(PathBuf::from("/proj/sub"), "b".to_owned());
            store.save(&registry).expect("save");

            let resolved = store
                .resolve(None, None, Some(Path::new("/proj/sub/deep")))
                .expect("bound");
            assert_eq!(resolved.name, "b");
            assert_eq!(
                resolved.source,
                Source::Directory(PathBuf::from("/proj/sub"))
            );
        }

        #[dialog_common::test]
        fn it_errors_outside_any_binding() {
            let (_tmp, store) = store();
            store.save(&bound_registry()).expect("save");

            let err = store
                .resolve(None, None, Some(Path::new("/elsewhere")))
                .expect_err("no binding");
            assert!(matches!(err, SpaceError::NoSelection), "{err}");
        }

        #[dialog_common::test]
        fn it_prefers_the_environment_over_a_binding() {
            let (_tmp, store) = store();
            store.save(&bound_registry()).expect("save");

            let resolved = store
                .resolve(None, Some("b"), Some(Path::new("/proj")))
                .expect("env");
            assert_eq!(resolved.name, "b");
            assert_eq!(resolved.source, Source::Env);
        }

        #[dialog_common::test]
        fn it_prefers_the_flag_over_a_binding() {
            let (_tmp, store) = store();
            store.save(&bound_registry()).expect("save");

            let resolved = store
                .resolve(Some("b"), None, Some(Path::new("/proj")))
                .expect("flag");
            assert_eq!(resolved.name, "b");
            assert_eq!(resolved.source, Source::Flag);
        }

        #[dialog_common::test]
        fn it_blames_the_binding_for_an_orphaned_name() {
            let (_tmp, store) = store();
            // `a` is bound at `/proj` but was never registered —
            // the hand-edit-the-file scenario `space rm` normally
            // prevents by pruning bindings alongside the entry.
            let mut registry = registry_with(&[("b", "/s/b")], Some("b"));
            registry
                .bindings
                .insert(PathBuf::from("/proj"), "a".to_owned());
            store.save(&registry).expect("save");

            let err = store
                .resolve(None, None, Some(Path::new("/proj")))
                .expect_err("orphaned binding");
            let SpaceError::Unknown { binding, .. } = &err else {
                panic!("{err}");
            };
            assert_eq!(binding.as_deref(), Some(Path::new("/proj")));
            assert!(err.to_string().contains("/proj"), "{err}");
            assert!(err.to_string().contains("space unbind"), "{err}");
        }

        #[dialog_common::test]
        fn it_leaves_the_unknown_hint_unchanged_for_the_flag_case() {
            let (_tmp, store) = store();
            store
                .save(&registry_with(&[("a", "/s/a")], None))
                .expect("save");

            let err = store
                .resolve(Some("nope"), None, None)
                .expect_err("unknown flag selection");
            let SpaceError::Unknown { binding, .. } = &err else {
                panic!("{err}");
            };
            assert_eq!(*binding, None);
            assert!(!err.to_string().contains("space unbind"), "{err}");
        }
    }

    mod binding {
        use super::*;

        #[dialog_common::test]
        fn it_binds_a_directory_and_reports_the_previous_binding() {
            let (_tmp, store) = store();
            store
                .save(&registry_with(&[("a", "/s/a"), ("b", "/s/b")], None))
                .expect("save");

            let first = bind(&store, "a", Path::new("/proj")).expect("bind");
            assert_eq!(first.name, "a");
            assert_eq!(first.previous, None);
            assert_eq!(first.directory, PathBuf::from("/proj"));

            let second = bind(&store, "b", Path::new("/proj")).expect("rebind");
            assert_eq!(second.previous.as_deref(), Some("a"));
            assert_eq!(
                store.load().expect("load").bindings.get(Path::new("/proj")),
                Some(&"b".to_owned())
            );
        }

        #[dialog_common::test]
        fn it_refuses_to_bind_an_unknown_space() {
            let (_tmp, store) = store();
            store
                .save(&registry_with(&[("a", "/s/a")], None))
                .expect("save");

            let err = bind(&store, "nope", Path::new("/proj")).expect_err("unknown");
            assert!(matches!(err, SpaceError::Unknown { .. }), "{err}");
            assert!(
                store.load().expect("load").bindings.is_empty(),
                "a failed bind must not write"
            );
        }

        #[dialog_common::test]
        fn it_unbinds_only_an_exact_match_and_names_the_ancestor() {
            let (_tmp, store) = store();
            store
                .save(&registry_with(&[("a", "/s/a")], None))
                .expect("save");
            bind(&store, "a", Path::new("/proj")).expect("bind");

            let err = unbind(&store, Path::new("/proj/sub")).expect_err("not bound here");
            assert!(err.to_string().contains("/proj is bound to a"), "{err}");
            assert!(
                !store.load().expect("load").bindings.is_empty(),
                "a subdirectory unbind must not unbind the parent"
            );

            let outcome = unbind(&store, Path::new("/proj")).expect("unbind");
            assert_eq!(outcome.name, "a");
            assert!(store.load().expect("load").bindings.is_empty());
        }

        #[dialog_common::test]
        fn it_prunes_bindings_when_the_space_is_removed() {
            let (_tmp, store) = store();
            store
                .save(&registry_with(&[("a", "/s/a"), ("b", "/s/b")], None))
                .expect("save");
            bind(&store, "a", Path::new("/proj")).expect("bind a");
            bind(&store, "b", Path::new("/other")).expect("bind b");

            let outcome = remove(&store, "a", Data::Keep).expect("remove");
            assert_eq!(outcome.unbound, vec![PathBuf::from("/proj")]);

            let bindings = store.load().expect("load").bindings;
            assert_eq!(bindings.get(Path::new("/other")), Some(&"b".to_owned()));
            assert!(!bindings.contains_key(Path::new("/proj")));
        }
    }

    mod removal {
        use super::*;

        /// A failed delete must leave the space registered. The
        /// alternative — name unregistered, data still on disk — is
        /// the exact state this command exists to prevent, and
        /// reaching it by accident is worse than failing loudly.
        #[dialog_common::test]
        fn it_keeps_the_entry_registered_when_the_delete_fails() {
            let (tmp, store) = store();
            // A regular file where a site directory should be:
            // `remove_dir_all` refuses it, and not with NotFound.
            let site = tmp.path().join("not-a-directory");
            std::fs::write(&site, b"").expect("write");
            store
                .save(&registry_with(
                    &[("a", site.to_str().expect("utf-8 path"))],
                    None,
                ))
                .expect("save");

            let err = remove(&store, "a", Data::Delete).expect_err("delete fails");
            assert!(err.to_string().contains("still registered"), "{err}");
            assert!(
                store.load().expect("load").spaces.contains_key("a"),
                "the entry survives a failed delete"
            );
        }

        #[dialog_common::test]
        fn it_counts_only_unregistered_site_directories_as_orphans() {
            let (tmp, store) = store();
            let live = store.canonical_site("live");
            let kept = store.canonical_site("kept");
            std::fs::create_dir_all(&live).expect("live");
            std::fs::create_dir_all(&kept).expect("kept");
            let registry = registry_with(&[("live", live.to_str().expect("utf-8 path"))], None);
            store.save(&registry).expect("save");

            assert_eq!(
                store.orphaned_sites(&registry),
                vec![kept.canonicalize().expect("canonicalize kept")]
            );
            // A store whose `spaces/` root does not exist yet has
            // nothing to report rather than something to fail on.
            let empty = SpaceStore::at(tmp.path().join("nowhere"));
            assert!(empty.orphaned_sites(&registry).is_empty());
        }

        #[dialog_common::test]
        fn it_hides_only_marked_tonk_stages_from_orphan_diagnostics() {
            let (_tmp, store) = store();
            let registry = Registry::default();
            let destination = store.canonical_site("retry");
            let staged =
                crate::staged_directory::StagedDirectory::beside(&destination, "account-pull")
                    .expect("stage");
            std::fs::write(staged.path().join("partial"), b"partial").expect("partial state");
            let staged_path = staged.path().canonicalize().expect("canonical stage");
            let hidden_user_data = store.spaces_root().join(".hidden-user-data");
            let stage_shaped_user_data =
                store.spaces_root().join(".tonk-stage-account-pull-ABCDEF");
            let visible_user_data = store.spaces_root().join("visible-user-data");
            std::fs::create_dir(&hidden_user_data).expect("hidden user directory");
            std::fs::create_dir(&stage_shaped_user_data).expect("unmarked stage-shaped directory");
            std::fs::create_dir(&visible_user_data).expect("visible user directory");

            let orphans = store.orphaned_sites(&registry);
            assert!(
                !orphans.contains(&staged_path),
                "an interrupted Tonk stage is internal retry state: {orphans:?}"
            );
            assert!(
                orphans.contains(&hidden_user_data.canonicalize().expect("canonical hidden")),
                "arbitrary hidden data is still reported: {orphans:?}"
            );
            assert!(
                orphans.contains(
                    &stage_shaped_user_data
                        .canonicalize()
                        .expect("canonical stage-shaped data")
                ),
                "a stage-shaped name without its matching marker is still reported: {orphans:?}"
            );
            assert!(
                orphans.contains(&visible_user_data.canonicalize().expect("canonical visible")),
                "visible unregistered data is still reported: {orphans:?}"
            );
        }
    }

    mod naming {
        use super::*;

        #[test]
        fn it_accepts_conservative_slugs() {
            for name in ["a", "garden", "work-2", "a_b", "0day"] {
                assert!(validate_name(name).is_ok(), "{name}");
            }
        }

        #[test]
        fn it_rejects_everything_else() {
            for name in [
                "", "Garden", "-lead", "_lead", "sp ace", "dot.", "sl/ash", "über",
            ] {
                assert!(validate_name(name).is_err(), "{name}");
            }
        }

        #[test]
        fn derived_names_are_always_valid() {
            for label in [
                "Untitled",
                "Untitled 2",
                "Tonk Team",
                "My Garden",
                "  ",
                "",
                "日本語",
                "../etc",
                "/absolute",
                "-lead",
                "Garden_Bed",
            ] {
                let derived = derive_name(label, |_| false);
                validate_name(&derived)
                    .unwrap_or_else(|error| panic!("{label:?} derived {derived:?}: {error}"));
            }
        }

        #[test]
        fn derived_names_lowercase_and_hyphenate_labels() {
            for (label, expected) in [
                ("Untitled", "untitled"),
                ("Untitled 2", "untitled-2"),
                ("Tonk Team", "tonk-team"),
                ("Garden_Bed", "garden_bed"),
                ("_ 2 Gardens", "2-gardens"),
                ("日本語", "space"),
                ("", "space"),
            ] {
                assert_eq!(derive_name(label, |_| false), expected, "{label}");
            }
        }

        #[test]
        fn derived_names_step_aside_from_taken_ones() {
            let taken = ["tonk-team", "tonk-team-2"];
            assert_eq!(
                derive_name("Tonk Team", |name| taken.contains(&name)),
                "tonk-team-3"
            );
        }

        /// A label is not a path. `derive_name` is the only thing
        /// standing between an account-directory label and a directory
        /// created under `spaces/`, so a label that looks like a path
        /// must come out as one harmless component.
        #[test]
        fn derived_names_cannot_escape_the_spaces_root() {
            let store = SpaceStore::at(std::path::Path::new("/store"));
            for label in ["../escape", "/etc/passwd", "a/b", "..", "."] {
                let derived = derive_name(label, |_| false);
                let site = store.canonical_site(&derived);
                assert_eq!(
                    site.parent(),
                    Some(store.spaces_root().as_path()),
                    "{label:?} derived {derived:?} escaping to {}",
                    site.display()
                );
            }
        }
    }
}

#[cfg(test)]
mod connection_registry_tests {
    use super::*;
    use crate::connections::ConnectionBinding;

    fn binding(id: &str) -> ConnectionBinding {
        ConnectionBinding {
            version: 1,
            id: id.into(),
            subject: format!("did:key:{id}"),
            recipient: format!("did:key:{id}-recipient"),
            grant_cids: vec![format!("{id}-grant")],
        }
    }

    #[test]
    fn connection_registry_create_allows_same_store_account_initialization() {
        let temp = tempfile::tempdir().unwrap();
        let store = SpaceStore::at(temp.path().join("state"));
        let target = store.canonical_site("created");
        let config = crate::site::SiteConfig {
            profile_name: "registry-create".into(),
            profile_directory: dialog_effects::storage::Directory::At(
                temp.path().join("profile").to_string_lossy().into_owned(),
            ),
            require_account: false,
            provision_account_spaces: false,
            account_store: store.clone(),
        };
        // Simulate an account transition already holding its lock. Initialization
        // reaches that boundary after creating the target directory. A registry
        // mutation must still complete, or the two lock orders can deadlock.
        let account = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(crate::account_session::exclusive_transition_guard(&store))
            .unwrap();
        let creating = store.clone();
        let creator = std::thread::spawn(move || {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap()
                .block_on(create(&creating, "created", None, None, config))
        });
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while !target.exists() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(
            target.exists(),
            "creation never reached site initialization"
        );
        let writing = store.clone();
        let (sent, received) = std::sync::mpsc::channel();
        let writer = std::thread::spawn(move || {
            sent.send(writing.set_account(None)).unwrap();
        });
        let before_release = received.recv_timeout(std::time::Duration::from_secs(2));
        // Release before asserting, so even a regression unwinds both workers.
        drop(account);
        writer.join().unwrap();
        creator.join().unwrap().unwrap();
        before_release
            .expect("registry lock held while waiting for same-store account lock")
            .unwrap();
        assert!(store.load().unwrap().spaces.contains_key("created"));
    }

    #[test]
    fn connection_registry_publication_and_replay_preserve_other_state() {
        let temp = tempfile::tempdir().unwrap();
        let store = SpaceStore::at(temp.path().join("state"));
        let replica = temp.path().join("replica");
        let directory = temp.path().join("project");
        std::fs::create_dir_all(&replica).unwrap();
        std::fs::create_dir_all(&directory).unwrap();
        std::fs::write(replica.join("unsynced"), b"local work").unwrap();
        let original: Registry = serde_json::from_value(serde_json::json!({
            "spaces": {"legacy": {"site": "/retained/legacy"}},
            "bindings": {"/retained/project": "legacy"},
            "account": {"root": "retained-account", "futureAccountField": 7},
            "futureRegistryField": {"keep": true}
        }))
        .unwrap();
        store.save(&original).unwrap();
        let credential = binding("invitation");
        register_connection_bound(
            &store,
            "agent",
            &replica,
            Some(&directory),
            credential.clone(),
        )
        .unwrap();
        let saved = store.load().unwrap();
        assert_eq!(saved.account, original.account);
        assert_eq!(saved.extra, original.extra);
        assert_eq!(saved.spaces.get("legacy"), original.spaces.get("legacy"));
        assert_eq!(
            saved.bindings.get(Path::new("/retained/project")),
            Some(&"legacy".to_owned())
        );
        assert_eq!(saved.spaces["agent"].connection.as_ref(), Some(&credential));
        assert_eq!(
            saved.bindings.get(&directory.canonicalize().unwrap()),
            Some(&"agent".to_owned())
        );
        register_connection_bound(&store, "agent", &replica, Some(&directory), credential).unwrap();
        assert_eq!(
            store.load().unwrap(),
            saved,
            "retry must preserve the complete snapshot"
        );
        assert_eq!(
            std::fs::read(replica.join("unsynced")).unwrap(),
            b"local work"
        );
    }

    #[test]
    fn connection_registry_repairs_only_matching_marked_legacy_entry() {
        let temp = tempfile::tempdir().unwrap();
        let store = SpaceStore::at(temp.path().join("state"));
        let replica = temp.path().join("replica");
        std::fs::create_dir_all(&replica).unwrap();
        let credential = binding(&"a".repeat(64));
        let mut original = store.load().unwrap();
        original
            .spaces
            .insert("agent".into(), SpaceEntry::at(replica.clone()));
        store.save(&original).unwrap();
        let snapshot = std::fs::read(store.registry_path()).unwrap();
        // An ordinary unmarked replica must never convert through this repair.
        assert!(
            register_connection_bound(&store, "agent", &replica, None, credential.clone()).is_err()
        );
        assert_eq!(std::fs::read(store.registry_path()).unwrap(), snapshot);
        let marker = serde_json::json!({
            "binding": credential, "remote": "https://example.test/ucan/",
            "grants": [], "validated_at": 1, "phase": "ready"
        });
        std::fs::write(
            replica.join(crate::connections::MARKER_FILE),
            serde_json::to_vec(&marker).unwrap(),
        )
        .unwrap();
        assert!(
            register_connection_bound(&store, "agent", &replica, None, binding(&"b".repeat(64)))
                .is_err()
        );
        assert_eq!(std::fs::read(store.registry_path()).unwrap(), snapshot);
        // Registration consumes authority already validated by open_bound/import_at;
        // this fixture exercises only recovery of the additive registry metadata.
        register_connection_bound(&store, "agent", &replica, None, credential.clone()).unwrap();
        let mut expected = original;
        expected.spaces.get_mut("agent").unwrap().connection = Some(credential);
        expected.spaces.get_mut("agent").unwrap().site = replica.canonicalize().unwrap();
        assert_eq!(store.load().unwrap(), expected);
    }

    #[test]
    fn connection_registry_collisions_publish_nothing_and_preserve_local_work() {
        let temp = tempfile::tempdir().unwrap();
        let store = SpaceStore::at(temp.path().join("state"));
        let first = temp.path().join("first");
        let second = temp.path().join("second");
        let directory = temp.path().join("project");
        for path in [&first, &second, &directory] {
            std::fs::create_dir_all(path).unwrap();
        }
        std::fs::write(second.join("unsynced"), b"retained").unwrap();
        register_connection_bound(&store, "first", &first, Some(&directory), binding("first"))
            .unwrap();
        let saved = std::fs::read(store.registry_path()).unwrap();
        for (name, site, target, credentials) in [
            ("first", &second, None, binding("second")),
            ("first", &first, None, binding("different")),
            (
                "second",
                &second,
                Some(directory.as_path()),
                binding("second"),
            ),
            ("duplicate", &first, None, binding("first")),
        ] {
            assert!(register_connection_bound(&store, name, site, target, credentials).is_err());
            assert_eq!(std::fs::read(store.registry_path()).unwrap(), saved);
        }
        assert_eq!(std::fs::read(second.join("unsynced")).unwrap(), b"retained");
    }

    #[test]
    fn connection_registry_concurrent_imports_and_account_write_preserve_each_other() {
        let temp = tempfile::tempdir().unwrap();
        let store = SpaceStore::at(temp.path().join("state"));
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(9));
        let mut writers = Vec::new();
        for index in 0..8 {
            let root = temp.path().join(format!("replica-{index}"));
            std::fs::create_dir_all(&root).unwrap();
            let store = store.clone();
            let barrier = barrier.clone();
            writers.push(std::thread::spawn(move || {
                barrier.wait();
                register_connection_bound(
                    &store,
                    &format!("agent-{index}"),
                    &root,
                    None,
                    binding(&format!("key-{index}")),
                )
                .unwrap();
            }));
        }
        barrier.wait();
        store
            .set_account(Some(AccountRecord::new("account-changed-concurrently")))
            .unwrap();
        for writer in writers {
            writer.join().unwrap();
        }
        let saved = store.load().unwrap();
        assert_eq!(saved.spaces.len(), 8);
        assert_eq!(saved.account.unwrap().root, "account-changed-concurrently");
        for index in 0..8 {
            assert_eq!(
                saved.spaces[&format!("agent-{index}")].connection.as_ref(),
                Some(&binding(&format!("key-{index}")))
            );
        }
    }
}
