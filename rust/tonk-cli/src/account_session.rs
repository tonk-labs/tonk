//! Durable native account-session state and cross-process transition locking.

use std::fs::{File, OpenOptions};
use std::io::Write as _;
use std::path::PathBuf;

use anyhow::{Context, Result};
use dialog_peer::{Peer, Session};
use dialog_storage::provider::storage::NativeSpace;
use dialog_varsig::Did;
use serde::{Deserialize, Serialize};

use crate::space::SpaceStore;

/// Credential site containing the sole native remote-account authority state.
pub const ACCOUNT_SESSION_SITE: &str = "tonk-account-session-v1";
const VERSION: u8 = 2;
const LOCK_FILE: &str = "account-session.lock";
const STATE_FILE_PREFIX: &str = ACCOUNT_SESSION_SITE;

/// One durable account-session transition record.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountSessionState {
    /// Record version.
    pub version: u8,
    /// The only attachment authorized for remote account access.
    pub active: Option<ActiveAccount>,
    /// Crash-recoverable activation or a legacy browser handoff.
    pub pending_login: Option<PendingLogin>,
    /// Recoverable replacement, independent of signed-out login.
    #[serde(default)]
    pub replacement: Option<AccountReplacement>,
    /// Account that owns the pre-replacement profile main branch.
    #[serde(default)]
    pub legacy_repository_root: Option<String>,
}

impl Default for AccountSessionState {
    fn default() -> Self {
        Self {
            version: VERSION,
            replacement: None,
            legacy_repository_root: None,
            active: None,
            pending_login: None,
        }
    }
}

fn validate_state(state: &AccountSessionState) -> Result<()> {
    if state.version != VERSION && state.version != 1 {
        anyhow::bail!(
            "unsupported account-session state version {}",
            state.version
        );
    }
    if state.active.is_some() && state.pending_login.is_some() {
        anyhow::bail!("account-session state cannot be active and pending simultaneously");
    }
    if let Some(journal) = &state.replacement
        && (state.version != VERSION
            || state.pending_login.is_some()
            || journal.operation_id.is_empty()
            || (state.active.as_ref() != Some(&journal.previous)
                && state.active.as_ref() != Some(&journal.replacement)))
    {
        anyhow::bail!("invalid account replacement journal");
    }
    Ok(())
}

/// Exact generations retained until compatibility projections converge.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountReplacement {
    /// Unique identifier for this operation.
    pub operation_id: String,
    /// Attachment that remains authorized until canonical commit.
    pub previous: ActiveAccount,
    /// Independently validated replacement attachment.
    pub replacement: ActiveAccount,
}

/// Provider sign-in phase visible without opening a Dialog profile.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LocalPhase {
    /// No canonical session state exists or it is inactive.
    SignedOut,
    /// A browser handoff is durable but not active yet.
    Pending,
    /// One provider attachment is active.
    Active,
}

/// Inspect a profile store without creating locks, directories, or profiles.
pub fn inspect_local(store: &SpaceStore) -> Result<LocalPhase> {
    let account = store.account_dir();
    let entries = match std::fs::read_dir(&account) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(LocalPhase::SignedOut);
        }
        Err(error) => {
            return Err(error).with_context(|| {
                format!("failed to inspect account state at {}", account.display())
            });
        }
    };
    for entry in entries {
        let entry = entry?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if !name.starts_with(STATE_FILE_PREFIX) || !name.ends_with(".json") {
            continue;
        }
        let bytes = std::fs::read(entry.path())?;
        let state: AccountSessionState =
            serde_json::from_slice(&bytes).context("stored account-session state is malformed")?;
        validate_state(&state)?;
        return Ok(if state.active.is_some() {
            LocalPhase::Active
        } else if state.pending_login.is_some() {
            LocalPhase::Pending
        } else {
            LocalPhase::SignedOut
        });
    }
    Ok(LocalPhase::SignedOut)
}

/// Canonical account for registry readers that have not opened a profile.
/// Absence of a canonical file leaves legacy registry migration unchanged.
pub(crate) fn registry_account(store: &SpaceStore) -> Result<Option<Option<ActiveAccount>>> {
    if !store.account_dir().exists() {
        return Ok(None);
    }
    let _guard = shared_remote_guard_now(store)?;
    for entry in std::fs::read_dir(store.account_dir())? {
        let entry = entry?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.starts_with(STATE_FILE_PREFIX) && name.ends_with(".json") {
            let state: AccountSessionState = serde_json::from_slice(&std::fs::read(entry.path())?)?;
            validate_state(&state)?;
            return Ok(Some(state.active));
        }
    }
    Ok(None)
}

/// Durable login recovery phase.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PendingLogin {
    /// A legacy browser handoff whose process-local callback cannot be
    /// resumed. A new client reports this state and asks the user to log out.
    Waiting {
        /// Provider service URL.
        provider: String,
        /// Raw one-time secret needed to resume consumption.
        secret: String,
        /// Hash sent to the provider.
        token_hash: String,
    },
    /// Grant material is durable locally and activation can be replayed.
    Activating {
        /// Exact completed account generation.
        account: ActiveAccount,
    },
}

/// Exact account grant authorized for current remote use.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActiveAccount {
    /// Passkey credential identifier.
    pub credential_id: String,
    /// Account root DID.
    pub root_did: String,
    /// CID of the exact root-to-device grant.
    pub delegation_cid: String,
    /// Exact root-to-device grant bytes, hex encoded.
    pub delegation_hex: String,
    /// Exact account repository descriptor bytes, hex encoded.
    pub remote: Option<String>,
    /// Service-generated attachment generation.
    pub attachment_id: String,
    /// Provider attachment time.
    pub attached_at: u64,
}

/// Held shared lock covering active-state read through remote dispatch.
pub struct AccountSessionReadGuard {
    _file: File,
    _local: Local,
    store: SpaceStore,
}

/// Held exclusive lock covering one account lifecycle transition.
pub struct AccountSessionWriteGuard {
    _file: File,
    _local: Local,
    store: SpaceStore,
}

/// This process's side of the account-session lock.
///
/// The file lock orders processes. Within one process — the daemon, where
/// many commands run as tasks on one thread — a task must not block that
/// thread on a file lock another of its tasks holds, so takers first wait
/// here, asynchronously, and only then lock the file, off the thread.
/// Readers are preferred: a task holding the shared lock may take it again
/// (a remote call inside a remote call) without queueing behind a writer.
struct LocalLock {
    state: std::sync::Mutex<(usize, bool)>,
    changed: tokio::sync::Notify,
}

/// One hold on a [`LocalLock`], released when dropped.
struct Local {
    lock: std::sync::Arc<LocalLock>,
    exclusive: bool,
}

impl Drop for Local {
    fn drop(&mut self) {
        {
            let mut state = self.lock.state.lock().expect("account lock state");
            if self.exclusive {
                state.1 = false;
            } else {
                state.0 -= 1;
            }
        }
        self.lock.changed.notify_waiters();
    }
}

fn local_lock(path: &std::path::Path) -> std::sync::Arc<LocalLock> {
    static LOCKS: std::sync::OnceLock<
        std::sync::Mutex<std::collections::HashMap<PathBuf, std::sync::Arc<LocalLock>>>,
    > = std::sync::OnceLock::new();
    LOCKS
        .get_or_init(Default::default)
        .lock()
        .expect("account lock registry")
        .entry(path.to_owned())
        .or_insert_with(|| {
            std::sync::Arc::new(LocalLock {
                state: std::sync::Mutex::new((0, false)),
                changed: tokio::sync::Notify::new(),
            })
        })
        .clone()
}

impl LocalLock {
    fn try_take(self: &std::sync::Arc<Self>, exclusive: bool) -> Option<Local> {
        let mut state = self.state.lock().expect("account lock state");
        let free = if exclusive {
            state.0 == 0 && !state.1
        } else {
            !state.1
        };
        if !free {
            return None;
        }
        if exclusive {
            state.1 = true;
        } else {
            state.0 += 1;
        }
        Some(Local {
            lock: self.clone(),
            exclusive,
        })
    }

    async fn take(self: &std::sync::Arc<Self>, exclusive: bool) -> Local {
        loop {
            let changed = self.changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            if let Some(local) = self.try_take(exclusive) {
                return local;
            }
            changed.await;
        }
    }
}

/// Exclusive token retained from durable activation staging through final
/// promotion. Its contents are intentionally private: only this module may
/// decide which staged generation the token authorizes.
pub struct AccountActivationGuard {
    _guard: AccountSessionWriteGuard,
    pending: PendingLogin,
}

fn lock_file(store: &SpaceStore) -> Result<File> {
    let dir = store.account_dir();
    std::fs::create_dir_all(&dir)
        .with_context(|| format!("failed to create account state at {}", dir.display()))?;
    OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(dir.join(LOCK_FILE))
        .context("failed to open the account-session lock")
}

fn lock_path(store: &SpaceStore) -> PathBuf {
    store.account_dir().join(LOCK_FILE)
}

/// Lock `file` off the async thread: another process may hold it.
async fn lock_file_blocking(file: File, exclusive: bool) -> Result<File> {
    tokio::task::spawn_blocking(move || {
        if exclusive {
            file.lock()
        } else {
            file.lock_shared()
        }
        .map(|()| file)
    })
    .await
    .context("the account-session lock task failed")?
    .with_context(|| {
        format!(
            "failed to acquire the account-session {} lock",
            if exclusive { "write" } else { "read" }
        )
    })
}

/// Acquire the cross-process shared remote-dispatch guard.
pub async fn shared_remote_guard(store: &SpaceStore) -> Result<AccountSessionReadGuard> {
    let file = lock_file(store)?;
    let local = local_lock(&lock_path(store)).take(false).await;
    let file = lock_file_blocking(file, false).await?;
    Ok(AccountSessionReadGuard {
        _file: file,
        _local: local,
        store: store.clone(),
    })
}

/// [`shared_remote_guard`] for a caller that cannot wait: fails at once
/// when a task of this process is changing the account.
pub fn shared_remote_guard_now(store: &SpaceStore) -> Result<AccountSessionReadGuard> {
    let file = lock_file(store)?;
    let local = local_lock(&lock_path(store))
        .try_take(false)
        .context("the account is being changed; try again")?;
    crate::invocation::lock(&file, false)
        .context("failed to acquire the account-session read lock")?;
    Ok(AccountSessionReadGuard {
        _file: file,
        _local: local,
        store: store.clone(),
    })
}

/// Acquire the cross-process exclusive account-transition guard.
pub async fn exclusive_transition_guard(store: &SpaceStore) -> Result<AccountSessionWriteGuard> {
    let file = lock_file(store)?;
    let local = local_lock(&lock_path(store)).take(true).await;
    let file = lock_file_blocking(file, true).await?;
    Ok(AccountSessionWriteGuard {
        _file: file,
        _local: local,
        store: store.clone(),
    })
}

fn state_path(profile: &Peer<NativeSpace>, store: &SpaceStore) -> Result<PathBuf> {
    let profile_key = blake3::hash(profile.did().as_ref().as_bytes()).to_hex();
    Ok(store
        .account_dir()
        .join(format!("{STATE_FILE_PREFIX}-{profile_key}.json")))
}

fn legacy_provider_bytes(
    result: std::result::Result<Vec<u8>, dialog_effects::credential::CredentialError>,
) -> Result<Option<Vec<u8>>> {
    match result {
        Ok(bytes) => Ok(Some(bytes)),
        Err(error) if crate::account_state::credential_is_missing(&error) => Ok(None),
        Err(error) => Err(error).context("failed to load the legacy account provider"),
    }
}

async fn load_raw(
    profile: &Peer<NativeSpace>,
    _operator: &Peer<NativeSpace, Session>,
    store: &SpaceStore,
) -> Result<Option<AccountSessionState>> {
    let path = state_path(profile, store)?;
    let bytes = match std::fs::read(&path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(error)
                .with_context(|| format!("failed to load account session at {}", path.display()));
        }
    };
    let state: AccountSessionState =
        serde_json::from_slice(&bytes).context("stored account-session state is malformed")?;
    validate_state(&state)?;
    Ok(Some(state))
}

async fn save_raw(
    profile: &Peer<NativeSpace>,
    _operator: &Peer<NativeSpace, Session>,
    store: &SpaceStore,
    state: &AccountSessionState,
) -> Result<()> {
    let path = state_path(profile, store)?;
    let parent = path
        .parent()
        .context("account-session path has no parent")?;
    std::fs::create_dir_all(parent)
        .with_context(|| format!("failed to create account state at {}", parent.display()))?;
    let tmp = path.with_extension("json.tmp");
    let bytes = serde_json::to_vec(state).context("failed to serialize account-session state")?;
    let mut file = OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .open(&tmp)
        .with_context(|| {
            format!(
                "failed to create account-session temp file {}",
                tmp.display()
            )
        })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        file.set_permissions(std::fs::Permissions::from_mode(0o600))
            .context("failed to protect account-session temp file")?;
    }
    file.write_all(&bytes)
        .context("failed to write account-session temp file")?;
    file.sync_all()
        .context("failed to sync account-session temp file")?;
    std::fs::rename(&tmp, &path)
        .with_context(|| format!("failed to atomically replace {}", path.display()))?;
    File::open(parent)
        .and_then(|directory| directory.sync_all())
        .context("failed to sync the account-session directory")?;
    Ok(())
}

/// Project the persisted root and provider record into an active session,
/// when both are present. This is used only to migrate legacy installs that
/// predate canonical account-session state.
async fn projected_active(
    profile: &Peer<NativeSpace>,
    operator: &Peer<NativeSpace, Session>,
) -> Result<Option<ActiveAccount>> {
    let Some(root) = crate::identity::local_root_with_operator(profile, operator).await? else {
        return Ok(None);
    };
    let _root_did: Did = root
        .root_did
        .parse()
        .context("stored root DID is invalid")?;
    let Some(bytes) = legacy_provider_bytes(
        profile
            .secrets()
            .site(crate::account::ACCOUNT_LINK_SITE)
            .load::<Vec<u8>>()
            .perform(profile)
            .await,
    )?
    else {
        return Ok(None);
    };
    if bytes.is_empty() {
        return Ok(None);
    }
    let Some(provider) = tonk_account::AccountProviderRecord::decode(&bytes)
        .context("stored provider record is unusable")?
    else {
        return Ok(None);
    };
    Ok(Some(ActiveAccount {
        credential_id: root.credential_id,
        root_did: root.root_did,
        delegation_cid: root.delegation_cid.clone(),
        delegation_hex: root.delegation_hex,
        remote: Some(provider.address().to_owned()),
        attachment_id: root.delegation_cid,
        attached_at: provider.attached_at().unwrap_or_default(),
    }))
}

/// Whether [`ensure_initialized`] would leave `state` as it is: no
/// replacement to finish, the current version, and no legacy root left to
/// record.
async fn is_settled(
    profile: &Peer<NativeSpace>,
    operator: &Peer<NativeSpace, Session>,
    state: &AccountSessionState,
) -> Result<bool> {
    if state.replacement.is_some() || state.version != VERSION {
        return Ok(false);
    }
    if state.legacy_repository_root.is_some() {
        return Ok(true);
    }
    // With no legacy root recorded, initialization records the active
    // account's root, else the local one, when there is either.
    if state.active.is_some() {
        return Ok(false);
    }
    Ok(crate::identity::local_root_with_operator(profile, operator)
        .await?
        .is_none())
}

/// Initialize canonical state once, migrating the legacy root/provider
/// projection while the caller holds the exclusive lock.
pub async fn ensure_initialized(
    profile: &Peer<NativeSpace>,
    operator: &Peer<NativeSpace, Session>,
    guard: &AccountSessionWriteGuard,
) -> Result<()> {
    if let Some(mut state) = load_raw(profile, operator, &guard.store).await? {
        let mut needs_save = state.replacement.is_some() || state.version != VERSION;
        if state.legacy_repository_root.is_none() {
            state.legacy_repository_root = match state.active.as_ref() {
                Some(active) => Some(active.root_did.clone()),
                None => crate::identity::local_root_with_operator(profile, operator)
                    .await?
                    .map(|root| root.root_did),
            };
            needs_save |= state.legacy_repository_root.is_some();
        }
        if state.replacement.is_some() {
            let account = state
                .active
                .as_ref()
                .context("replacement has no active account")?;
            crate::account::project_staged_account(profile, operator, account).await?;
            if state
                .replacement
                .as_ref()
                .is_some_and(|journal| account == &journal.replacement)
            {
                let mut record = crate::space::AccountRecord::new(account.root_did.clone());
                record.access_remote = account.remote.clone();
                guard.store.set_account(Some(record))?;
            }
            state.replacement = None;
        }
        if state.version != VERSION {
            state.version = VERSION;
        }
        if needs_save {
            save_raw(profile, operator, &guard.store, &state).await?;
        }
        return Ok(());
    }
    let state = AccountSessionState {
        active: projected_active(profile, operator).await?,
        legacy_repository_root: crate::identity::local_root_with_operator(profile, operator)
            .await?
            .map(|root| root.root_did),
        ..Default::default()
    };
    save_raw(profile, operator, &guard.store, &state).await
}

/// Read one canonical generation after finishing interrupted projections.
///
/// A state with nothing left to finish is read under the shared lock: a
/// remote dispatch holds that lock for as long as its remote takes to
/// answer, and a read that only needs the state must not queue behind it
/// (in the daemon, a write's account-directory update would otherwise wait
/// out the background push it has just queued). Only a state that
/// [`ensure_initialized`] would rewrite takes the exclusive lock.
pub async fn snapshot(
    profile: &Peer<NativeSpace>,
    operator: &Peer<NativeSpace, Session>,
    store: &SpaceStore,
) -> Result<AccountSessionState> {
    {
        let _read = shared_remote_guard(store).await?;
        if let Some(state) = load_raw(profile, operator, store).await?
            && is_settled(profile, operator, &state).await?
        {
            return Ok(state);
        }
    }
    let guard = exclusive_transition_guard(store).await?;
    ensure_initialized(profile, operator, &guard).await?;
    load_raw(profile, operator, store)
        .await?
        .context("account session is missing")
}

/// Replace an exact active generation while retaining recovery material.
pub(crate) async fn replace_with_checkpoint(
    profile: &Peer<NativeSpace>,
    operator: &Peer<NativeSpace, Session>,
    store: &SpaceStore,
    previous: &ActiveAccount,
    replacement: &ActiveAccount,
    mut checkpoint: impl FnMut(usize) -> Result<()>,
) -> Result<()> {
    let guard = exclusive_transition_guard(store).await?;
    ensure_initialized(profile, operator, &guard).await?;
    let mut state = load_raw(profile, operator, store)
        .await?
        .unwrap_or_default();
    if state.active.as_ref() != Some(previous) || state.pending_login.is_some() {
        anyhow::bail!("account changed while awaiting approval; request a new handoff");
    }
    if state.legacy_repository_root.is_none() {
        state.legacy_repository_root = Some(previous.root_did.clone());
    }
    state.replacement = Some(AccountReplacement {
        operation_id: format!("{:032x}", rand::random::<u128>()),
        previous: previous.clone(),
        replacement: replacement.clone(),
    });
    save_raw(profile, operator, store, &state).await?;
    crate::account::project_account_with_checkpoint(
        profile,
        operator,
        replacement,
        &mut checkpoint,
    )
    .await?;
    checkpoint(3)?;
    state.active = Some(replacement.clone());
    if let Err(error) = save_raw(profile, operator, store, &state).await {
        // Rename may have succeeded even if the directory fsync failed.
        let committed = load_raw(profile, operator, store)
            .await?
            .is_some_and(|actual| actual.active.as_ref() == Some(replacement));
        if !committed {
            return Err(error)
                .context("replacement did not commit; previous account remains active");
        }
    }
    checkpoint(4)?;
    ensure_initialized(profile, operator, &guard).await
}

/// Persist the exact post-callback account generation before compatibility
/// projection writes begin, retaining the exclusive transition lock.
pub async fn stage_activation(
    profile: &Peer<NativeSpace>,
    operator: &Peer<NativeSpace, Session>,
    store: &SpaceStore,
    account: ActiveAccount,
) -> Result<AccountActivationGuard> {
    let guard = exclusive_transition_guard(store).await?;
    ensure_initialized(profile, operator, &guard).await?;
    let mut state = load_raw(profile, operator, store)
        .await?
        .unwrap_or_default();
    let pending = PendingLogin::Activating { account };
    match (&state.active, &state.pending_login) {
        (None, None) => {
            state.pending_login = Some(pending.clone());
            save_raw(profile, operator, store, &state).await?;
        }
        (None, Some(existing)) if existing == &pending => {}
        _ => {
            anyhow::bail!(
                "cannot stage account activation while another account transition exists"
            );
        }
    }
    Ok(AccountActivationGuard {
        _guard: guard,
        pending,
    })
}

/// Atomically promote the exact staged callback generation to active.
pub async fn finalize_activation(
    profile: &Peer<NativeSpace>,
    operator: &Peer<NativeSpace, Session>,
    guard: AccountActivationGuard,
    account: &ActiveAccount,
) -> Result<()> {
    let expected = PendingLogin::Activating {
        account: account.clone(),
    };
    if guard.pending != expected {
        anyhow::bail!("activation guard belongs to a different account generation");
    }
    let store = &guard._guard.store;
    let mut state = load_raw(profile, operator, store)
        .await?
        .context("account-session state has not been initialized")?;
    if state.active.is_some() || state.pending_login.as_ref() != Some(&expected) {
        anyhow::bail!("staged account activation changed before finalization");
    }
    state.active = Some(account.clone());
    state
        .legacy_repository_root
        .get_or_insert_with(|| account.root_did.clone());
    state.pending_login = None;
    save_raw(profile, operator, store, &state).await
}

/// Strictly read canonical state while the caller retains a shared lock.
pub async fn load_guarded(
    profile: &Peer<NativeSpace>,
    operator: &Peer<NativeSpace, Session>,
    guard: &AccountSessionReadGuard,
) -> Result<AccountSessionState> {
    load_raw(profile, operator, &guard.store)
        .await?
        .context("account-session state has not been initialized")
}

/// Read the sole active attachment under an existing shared guard.
pub async fn active_guarded(
    profile: &Peer<NativeSpace>,
    operator: &Peer<NativeSpace, Session>,
    guard: &AccountSessionReadGuard,
) -> Result<Option<ActiveAccount>> {
    Ok(load_guarded(profile, operator, guard).await?.active)
}

/// Commit local logout in one explicit profile store.
///
/// Logout is local-first: the durable transition never depends on a provider
/// being reachable. The returned attachments are notified best-effort.
pub async fn logout_transition_for_store(
    profile: &Peer<NativeSpace>,
    operator: &Peer<NativeSpace, Session>,
    store: &SpaceStore,
) -> Result<Vec<ActiveAccount>> {
    let guard = exclusive_transition_guard(store).await?;
    ensure_initialized(profile, operator, &guard).await?;
    let mut state = load_raw(profile, operator, store)
        .await?
        .unwrap_or_default();
    let existed = state.active.is_some() || state.pending_login.is_some();
    let mut detached = Vec::new();
    if let Some(active) = state.active.take() {
        detached.push(active);
    }
    if let Some(PendingLogin::Activating { account, .. }) = state.pending_login.take() {
        detached.push(account);
    }
    state.pending_login = None;
    if existed {
        save_raw(profile, operator, store, &state).await?;
        // Compatibility only: canonical state is already authoritative.
        let _ = profile
            .secrets()
            .site(crate::account::ACCOUNT_LINK_SITE)
            .save(Vec::<u8>::new())
            .perform(profile)
            .await;
    }
    Ok(detached)
}

#[cfg(feature = "integration-tests")]
pub(crate) async fn install_for_integration_test(
    profile: &Peer<NativeSpace>,
    operator: &crate::account_authority::AccountBoundOperator,
    state: &AccountSessionState,
) -> Result<()> {
    let store = operator.store();
    let _guard = exclusive_transition_guard(store).await?;
    save_raw(profile, operator.local(), store, state).await
}

#[cfg(test)]
mod tests {
    use dialog_capability::Subject;
    use dialog_effects::storage::Directory;

    use super::*;

    async fn isolated_session() -> (
        tempfile::TempDir,
        SpaceStore,
        Peer<NativeSpace>,
        Peer<NativeSpace, Session>,
    ) {
        let temp = tempfile::tempdir().unwrap();
        let store = SpaceStore::at(temp.path().join("state"));
        let profile_dir = Directory::At(temp.path().join("profiles").to_string_lossy().into());
        let profile = crate::site::open_profile(
            format!("account-session-test-{}", rand::random::<u64>()),
            profile_dir,
            true,
        )
        .await
        .unwrap();
        std::fs::create_dir_all(store.account_dir()).unwrap();
        let account_dir = store.account_dir().canonicalize().unwrap();
        let operator = profile
            .session(b"tonk/account-session-test/v1")
            .space(profile.state())
            .allow(Subject::any())
            .base(Directory::At(account_dir.to_string_lossy().into()))
            .build()
            .await
            .unwrap();
        (temp, store, profile, operator)
    }

    fn active_account(attachment_id: &str) -> ActiveAccount {
        ActiveAccount {
            credential_id: "credential".to_string(),
            root_did: "did:key:z6MkhFDyBYNT1Y1jNj8RJKVc7CWurCVPmrnGEGmbYxvwHJkX".to_string(),
            delegation_cid: "bafk-delegation".to_string(),
            delegation_hex: "00".to_string(),
            remote: Some("https://accounts.example/ucan/".to_string()),
            attachment_id: attachment_id.to_string(),
            attached_at: 42,
        }
    }

    #[dialog_common::test]
    async fn migration_preserves_the_v1_active_generation() {
        let (_temp, store, profile, operator) = isolated_session().await;
        let account = active_account("legacy-generation");
        let legacy = AccountSessionState {
            version: 1,
            active: Some(account.clone()),
            ..Default::default()
        };
        save_raw(&profile, &operator, &store, &legacy)
            .await
            .unwrap();
        let migrated = snapshot(&profile, &operator, &store).await.unwrap();
        assert_eq!(migrated.version, VERSION);
        assert_eq!(migrated.active, Some(account));
        assert!(migrated.replacement.is_none());
    }

    #[dialog_common::test]
    fn activating_decodes_the_legacy_duplicate_fields_but_does_not_reemit_them() {
        let account = active_account("legacy-generation");
        let legacy = serde_json::json!({
            "activating": {
                "provider": "https://accounts.example",
                "secret": "legacy-unused-secret",
                "account": account,
            }
        });

        let decoded: PendingLogin = serde_json::from_value(legacy).unwrap();

        assert_eq!(
            serde_json::to_value(decoded).unwrap(),
            serde_json::json!({
                "activating": {
                    "account": active_account("legacy-generation"),
                }
            })
        );
    }

    #[dialog_common::test]
    fn legacy_migration_distinguishes_absence_from_storage_failure() {
        use dialog_effects::credential::CredentialError;

        assert_eq!(
            legacy_provider_bytes(Err(CredentialError::NotFound("missing".to_owned()))).unwrap(),
            None
        );
        let error = legacy_provider_bytes(Err(CredentialError::Storage(
            "permission denied".to_owned(),
        )))
        .expect_err("a transient provider read failure must not become signed out");
        assert!(error.to_string().contains("legacy account provider"));
    }

    #[dialog_common::test]
    async fn inspect_local_distinguishes_signed_out_pending_and_active_states() {
        let (_temp, store, profile, operator) = isolated_session().await;

        assert_eq!(inspect_local(&store).unwrap(), LocalPhase::SignedOut);

        save_raw(&profile, &operator, &store, &AccountSessionState::default())
            .await
            .unwrap();
        assert_eq!(inspect_local(&store).unwrap(), LocalPhase::SignedOut);

        let mut state = AccountSessionState {
            pending_login: Some(PendingLogin::Waiting {
                provider: "https://accounts.example".to_string(),
                secret: "one-time-secret".to_string(),
                token_hash: "token-hash".to_string(),
            }),
            ..Default::default()
        };
        save_raw(&profile, &operator, &store, &state).await.unwrap();
        assert_eq!(inspect_local(&store).unwrap(), LocalPhase::Pending);

        state.pending_login = Some(PendingLogin::Activating {
            account: active_account("pending-generation"),
        });
        save_raw(&profile, &operator, &store, &state).await.unwrap();
        assert_eq!(inspect_local(&store).unwrap(), LocalPhase::Pending);

        state.pending_login = None;
        state.active = Some(active_account("active-generation"));
        save_raw(&profile, &operator, &store, &state).await.unwrap();
        assert_eq!(inspect_local(&store).unwrap(), LocalPhase::Active);
    }

    #[dialog_common::test]
    async fn active_and_pending_authority_fails_closed() {
        let (_temp, store, profile, operator) = isolated_session().await;
        let state = AccountSessionState {
            active: Some(active_account("active-generation")),
            pending_login: Some(PendingLogin::Activating {
                account: active_account("pending-generation"),
            }),
            ..Default::default()
        };
        save_raw(&profile, &operator, &store, &state).await.unwrap();

        let error =
            inspect_local(&store).expect_err("contradictory state must not be reported as active");
        assert!(error.to_string().contains("active and pending"));

        let guard = shared_remote_guard(&store).await.unwrap();
        let error = load_guarded(&profile, &operator, &guard)
            .await
            .expect_err("contradictory state must not authorize a remote request");
        assert!(error.to_string().contains("active and pending"));
    }

    #[dialog_common::test]
    async fn stage_activation_is_the_first_durable_post_callback_write() {
        let (_temp, store, profile, operator) = isolated_session().await;
        let account = active_account("callback-generation");

        let guard = stage_activation(&profile, &operator, &store, account.clone())
            .await
            .unwrap();

        assert_eq!(
            load_raw(&profile, &operator, &store).await.unwrap(),
            Some(AccountSessionState {
                version: VERSION,
                replacement: None,
                legacy_repository_root: None,
                active: None,
                pending_login: Some(PendingLogin::Activating { account }),
            })
        );
        drop(guard);
        assert_eq!(inspect_local(&store).unwrap(), LocalPhase::Pending);
    }

    #[dialog_common::test]
    async fn activation_resume_is_idempotent_and_rejects_a_different_generation() {
        let (_temp, store, profile, operator) = isolated_session().await;
        let account = active_account("callback-generation");
        let mut other = account.clone();
        other.delegation_cid = "fresh-delegation".to_owned();
        other.delegation_hex = "02".to_owned();

        drop(
            stage_activation(&profile, &operator, &store, account.clone())
                .await
                .unwrap(),
        );
        drop(
            stage_activation(&profile, &operator, &store, account.clone())
                .await
                .expect("reopening the exact generation is idempotent"),
        );

        let error = match stage_activation(&profile, &operator, &store, other).await {
            Ok(_) => panic!("a different callback generation must not replace pending state"),
            Err(error) => error,
        };
        assert!(error.to_string().contains("another account transition"));
        assert_eq!(
            load_raw(&profile, &operator, &store).await.unwrap(),
            Some(AccountSessionState {
                version: VERSION,
                replacement: None,
                legacy_repository_root: None,
                active: None,
                pending_login: Some(PendingLogin::Activating { account }),
            })
        );
    }

    #[dialog_common::test]
    async fn finalize_activation_promotes_only_the_exact_staged_generation() {
        let (_temp, store, profile, operator) = isolated_session().await;
        let account = active_account("callback-generation");
        let other = active_account("other-generation");

        let guard = stage_activation(&profile, &operator, &store, account.clone())
            .await
            .unwrap();
        let error = finalize_activation(&profile, &operator, guard, &other)
            .await
            .expect_err("a stale finalizer must not promote another generation");
        assert!(error.to_string().contains("different account generation"));

        assert_eq!(
            load_raw(&profile, &operator, &store).await.unwrap(),
            Some(AccountSessionState {
                version: VERSION,
                replacement: None,
                legacy_repository_root: None,
                active: None,
                pending_login: Some(PendingLogin::Activating {
                    account: account.clone(),
                }),
            })
        );

        let guard = stage_activation(&profile, &operator, &store, account.clone())
            .await
            .expect("the exact generation remains resumable");
        finalize_activation(&profile, &operator, guard, &account)
            .await
            .expect("the exact generation is promoted");
        assert_eq!(
            load_raw(&profile, &operator, &store).await.unwrap(),
            Some(AccountSessionState {
                version: VERSION,
                replacement: None,
                legacy_repository_root: Some(account.root_did.clone()),
                active: Some(account),
                pending_login: None,
            })
        );
    }

    #[dialog_common::test]
    async fn pre_commit_final_save_failure_preserves_the_pending_generation() {
        let (_temp, store, profile, operator) = isolated_session().await;
        let account = active_account("callback-generation");
        let guard = stage_activation(&profile, &operator, &store, account.clone())
            .await
            .unwrap();
        let tmp = state_path(&profile, &store)
            .unwrap()
            .with_extension("json.tmp");
        std::fs::create_dir(&tmp).unwrap();

        let error = finalize_activation(&profile, &operator, guard, &account)
            .await
            .expect_err("an obstructed atomic replacement must fail");
        assert!(
            error
                .to_string()
                .contains("failed to create account-session temp file"),
            "unexpected save failure: {error:#}"
        );
        assert_eq!(
            load_raw(&profile, &operator, &store).await.unwrap(),
            Some(AccountSessionState {
                version: VERSION,
                replacement: None,
                legacy_repository_root: None,
                active: None,
                pending_login: Some(PendingLogin::Activating { account }),
            })
        );
    }

    #[dialog_common::test]
    async fn stage_activation_resumes_the_identical_generation_after_restart() {
        let (_temp, store, profile, operator) = isolated_session().await;
        let account = active_account("callback-generation");
        let first = stage_activation(&profile, &operator, &store, account.clone())
            .await
            .unwrap();
        drop(first);
        let before = load_raw(&profile, &operator, &store).await.unwrap();

        let resumed = stage_activation(&profile, &operator, &store, account)
            .await
            .unwrap();

        assert_eq!(load_raw(&profile, &operator, &store).await.unwrap(), before);
        drop(resumed);
    }

    #[dialog_common::test]
    async fn logout_clears_a_durable_waiting_handoff() {
        let (_temp, store, profile, operator) = isolated_session().await;
        let state = AccountSessionState {
            pending_login: Some(PendingLogin::Waiting {
                provider: "https://accounts.example".to_string(),
                secret: "one-time-secret".to_string(),
                token_hash: "token-hash".to_string(),
            }),
            ..Default::default()
        };
        save_raw(&profile, &operator, &store, &state).await.unwrap();
        assert_eq!(inspect_local(&store).unwrap(), LocalPhase::Pending);

        let detached = logout_transition_for_store(&profile, &operator, &store)
            .await
            .unwrap();

        assert!(detached.is_empty());
        assert_eq!(inspect_local(&store).unwrap(), LocalPhase::SignedOut);
        assert_eq!(
            load_raw(&profile, &operator, &store)
                .await
                .unwrap()
                .unwrap()
                .pending_login,
            None
        );
    }

    #[dialog_common::test]
    async fn logout_detaches_a_durable_activating_generation_exactly_once() {
        let (_temp, store, profile, operator) = isolated_session().await;
        let pending_account = active_account("pending-generation");
        let state = AccountSessionState {
            pending_login: Some(PendingLogin::Activating {
                account: pending_account.clone(),
            }),
            ..Default::default()
        };
        save_raw(&profile, &operator, &store, &state).await.unwrap();

        assert_eq!(
            logout_transition_for_store(&profile, &operator, &store)
                .await
                .unwrap(),
            vec![pending_account]
        );
        assert_eq!(inspect_local(&store).unwrap(), LocalPhase::SignedOut);
        assert!(
            logout_transition_for_store(&profile, &operator, &store)
                .await
                .unwrap()
                .is_empty()
        );
    }
}
