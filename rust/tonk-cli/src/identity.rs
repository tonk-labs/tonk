//! Local profile management.
//!
//! The profile is the user's persistent identity. It lives in
//! the platform-specific data directory (`~/Library/Application
//! Support/dialog/` on macOS, `~/.local/share/dialog/` on
//! Linux), under the subdirectory named [`PROFILE_NAME`].

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use dialog_effects::credential::CredentialError;
use dialog_effects::storage::{Directory, Location};
use dialog_peer::{Peer, Session};
use dialog_storage::provider::storage::NativeSpace;
use dialog_ucan::UcanDelegation;
use dialog_ucan_core::DelegationChain;
use serde::{Deserialize, Serialize};

use crate::site::PROFILE_NAME;

/// Storage namespace dialog uses under the platform data dir.
/// Mirrors the constant in
/// `dialog-storage::storage::provider::fs::STORAGE_NAMESPACE`.
/// Vendored here because it isn't exposed publicly, and `--reset`
/// needs the on-disk path to set the profile aside.
const STORAGE_NAMESPACE: &str = "dialog";

/// Provider-neutral credential-store key for the durable local root.
pub const LOCAL_ROOT_SITE: &str = "tonk-local-root-v1";

/// Stable local-root record shared in shape with the browser worker.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalRoot {
    /// Opaque passkey credential identifier.
    pub credential_id: String,
    /// Root DID derived by the passkey ceremony.
    pub root_did: String,
    /// CID of the exact root-to-device grant.
    pub delegation_cid: String,
    /// Exact grant bytes, hex encoded.
    pub delegation_hex: String,
}

fn missing_credential(error: &CredentialError) -> bool {
    matches!(error, CredentialError::NotFound(_))
        || matches!(error, CredentialError::Storage(message) if message.contains("No such file or directory"))
}

/// Load the provider-neutral local root, if one has been provisioned.
///
/// Mounts the profile's account operator first: a bare
/// `Storage::default()` has no mounts, so performing a credential load
/// against one fails with "no mount for {did}" before it ever reaches
/// the store — on every machine, provisioned or not.
pub async fn local_root(profile: &Peer<NativeSpace>) -> Result<Option<LocalRoot>> {
    let store = crate::space::SpaceStore::open()?;
    local_root_in(profile, &store).await
}

/// Load the local root from one explicit native profile store.
pub async fn local_root_in(
    profile: &Peer<NativeSpace>,
    store: &crate::space::SpaceStore,
) -> Result<Option<LocalRoot>> {
    let operator = crate::account_state::credential_operator_for_store(profile, store).await?;
    local_root_for_store(profile, &operator, store).await
}

/// Read the canonical root while recovering interrupted account replacements.
pub(crate) async fn local_root_for_store(
    profile: &Peer<NativeSpace>,
    operator: &Peer<NativeSpace, Session>,
    store: &crate::space::SpaceStore,
) -> Result<Option<LocalRoot>> {
    let guard = crate::account_session::exclusive_transition_guard(store).await?;
    crate::account_session::ensure_initialized(profile, operator, &guard).await?;
    // Recovery has converged the projection and the guard prevents a new
    // replacement until this read finishes. Signed-out local roots survive.
    local_root_with_operator(profile, operator).await
}

/// Load the local root through an already-mounted site operator.
pub(crate) async fn local_root_with_operator(
    profile: &Peer<NativeSpace>,
    _operator: &Peer<NativeSpace, Session>,
) -> Result<Option<LocalRoot>> {
    let bytes = match profile
        .secrets()
        .site(LOCAL_ROOT_SITE)
        .load::<Vec<u8>>()
        .perform(profile)
        .await
    {
        Ok(bytes) if bytes.is_empty() => return Ok(None),
        Ok(bytes) => bytes,
        Err(error) if missing_credential(&error) => return Ok(None),
        Err(error) => return Err(error).context("failed to load the local root"),
    };
    serde_json::from_slice(&bytes)
        .map(Some)
        .context("stored local root is malformed")
}

/// Validate and persist exact root-to-device material from a browser handoff.
pub async fn save_local_root(
    profile: &Peer<NativeSpace>,
    credential_id: String,
    delegation_hex: String,
) -> Result<LocalRoot> {
    let operator = crate::account_state::credential_operator(profile).await?;
    save_local_root_with_operator(profile, &operator, credential_id, delegation_hex).await
}

/// [`save_local_root`] against a caller-supplied operator.
///
/// A caller that already holds an operator passes it rather than having one
/// resolved from the install behind its back — which would mount a different
/// profile and refuse.
pub async fn save_local_root_with_operator(
    profile: &Peer<NativeSpace>,
    operator: &Peer<NativeSpace, Session>,
    credential_id: String,
    delegation_hex: String,
) -> Result<LocalRoot> {
    let bytes = hex::decode(&delegation_hex).context("invalid local-root delegation hex")?;
    let chain = DelegationChain::try_from(bytes.as_slice())
        .context("invalid local-root delegation container")?;
    if chain.proof_cids().len() != 1 || chain.subject().is_some() {
        bail!("local-root delegation has an invalid shape");
    }
    if chain.audience() != &profile.did() {
        bail!("local-root delegation targets another device");
    }
    let proof = chain
        .proofs()
        .next()
        .context("local-root delegation is missing its proof")?;
    proof
        .verify_signature(&dialog_credentials::DidKeyResolver)
        .await
        .context("local-root delegation signature is invalid")?;
    let record = LocalRoot {
        credential_id,
        root_did: chain.issuer().to_string(),
        delegation_cid: chain.proof_cids()[0].to_string(),
        delegation_hex,
    };
    // The latest handoff replaces this compatibility projection. Historical
    // UCAN certificates remain installed for local repository writes.
    profile
        .access()
        .save(UcanDelegation(chain.clone()))
        .perform(operator)
        .await
        .context("failed to install the local-root delegation")?;
    profile
        .secrets()
        .site(LOCAL_ROOT_SITE)
        .save(serde_json::to_vec(&record).context("failed to serialize the local root")?)
        .perform(profile)
        .await
        .context("failed to persist the local root")?;
    // What the onboarding account sealed in tonk's own custody rows moves
    // into the profile's custody first, so handing the account over below
    // carries it to the signed-in account, as signing in does in a browser.
    if let Some(secret) = crate::onboarding::read_if_openable_in(profile, operator).await? {
        let branch = crate::custody::open_local_account_branch(profile, operator).await?;
        for (subject, reason) in
            crate::custody::migrate_onboarding(profile, operator, &branch, &secret, |_| async {
                Ok(())
            })
            .await?
        {
            eprintln!("warning: {subject} stayed in the onboarding custody: {reason}");
        }
    }
    // The peer now acts for the account it signed in to.
    tonk_account::peer::hand_over(profile, &chain)
        .await
        .context("failed to hand the profile's account over to the signed-in account")?;
    Ok(record)
}

/// Open the user's profile, creating it on first run.
pub async fn open() -> Result<Peer<NativeSpace>> {
    crate::site::open_profile(PROFILE_NAME, Directory::Profile, true).await
}

/// Set the profile aside and create a fresh one. The new profile has a
/// brand-new DID: every site (`.tonk/`) the previous identity owned will be
/// unreachable without re-delegation.
///
/// Answers where the previous one's key is now. Nothing else holds it, so it
/// is not destroyed: moved back, it is the profile again.
pub async fn reset() -> Result<(Peer<NativeSpace>, Vec<PathBuf>)> {
    // Not the refusal of every other command: it names a switch, and this one
    // would take the profile's key away under it.
    if crate::trial::holds_profile(&Location::new(Directory::Profile, PROFILE_NAME)).await? {
        bail!(
            "an earlier tonk wrote this profile, and a reset would put another in its place. \
             Nothing was changed. `tonk identity` without `--reset` says how this one is \
             converted; for a new one beside it, run tonk with HOME and XDG_DATA_HOME set to an \
             empty directory"
        );
    }
    let kept = set_aside(&profile_dir()?)?;
    let opened = open().await.with_context(|| {
        let kept: Vec<_> = kept.iter().map(|path| path.display().to_string()).collect();
        format!(
            "failed to create a new profile; the one before is kept: {}",
            kept.join(", ")
        )
    })?;
    Ok((opened, kept))
}

/// Move the profile's key out of its place in the credential store, and with it
/// the space `dir` that a profile from before its home was named by its DID
/// keeps under its name. Answers where they are. The key goes last, so a
/// failure on the way leaves it in its place.
fn set_aside(dir: &Path) -> Result<Vec<PathBuf>> {
    let keys = dir.parent().context("a profile is in a directory")?;
    let key = |name: &str| tonk_account::peer::kept_key_path(keys, name);
    let is_free = |name: &String| !key(name).exists() && !keys.join(name).exists();
    let mut names = (1..).map(|n: u32| format!("{PROFILE_NAME}-before-reset-{n}"));
    let name = names.find(is_free).context("no name is free")?;
    let mut kept: Vec<PathBuf> = Vec::new();
    for (from, to) in [
        (dir.to_owned(), keys.join(&name)),
        (key(PROFILE_NAME), key(&name)),
    ] {
        if from.exists() {
            std::fs::rename(&from, &to).with_context(|| match kept.first() {
                Some(moved) => format!(
                    "failed to set {} aside; its directory is kept: {}",
                    from.display(),
                    moved.display()
                ),
                None => format!("failed to set {} aside", from.display()),
            })?;
            kept.push(to);
        }
    }
    Ok(kept)
}

/// Whether a profile already exists on disk. Telemetry uses this to
/// avoid creating a profile as a side effect of computing a hashed
/// distinct id for a command that never touches the profile.
pub fn exists() -> bool {
    profile_dir()
        .map(|dir| {
            let kept = dir
                .parent()
                .is_some_and(|keys| tonk_account::peer::kept_key_path(keys, PROFILE_NAME).exists());
            kept || dir.is_dir()
        })
        .unwrap_or(false)
}

/// Filesystem path to the directory a profile from before its home was
/// named by its DID keeps its space in. Its parent is the profile
/// directory, where the credential store keeps the profile's key.
fn profile_dir() -> Result<PathBuf> {
    let data_dir = dirs::data_dir().context("could not determine platform data directory")?;
    Ok(data_dir.join(STORAGE_NAMESPACE).join(PROFILE_NAME))
}
