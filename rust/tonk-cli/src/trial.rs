//! Until the trial of dialog 0.6 is over, this build leaves what an earlier
//! release wrote as it is.
//!
//! Moving a space is for good and reaches everyone it is shared with, so a
//! person who builds this and runs it in their usual profile must not do it
//! by opening one. [`admit`] is asked before a profile or a space is opened,
//! and [`Shipped`] wherever a branch would be moved: one that is joined by
//! its link is written by an earlier release too.

use anyhow::{Context as _, Result};
use async_trait::async_trait;
use dialog_capability::{Subject, did};
use dialog_credentials::Ed25519Signer;
use dialog_effects::credential::CredentialError;
use dialog_effects::storage::{self as storage_fx, Directory, Location, LocationExt as _};
use dialog_peer::{Allowance, Peer};
use dialog_reactor::Libraries;
use dialog_repository::{ACCESS_BRANCH, Repository};
use dialog_storage::provider::storage::{NativeSpace, Storage};
use dialog_varsig::Principal as _;
use tonk_account::MAIN_BRANCH;

/// The variable that asks for it.
pub const CONVERT: &str = "TONK_CONVERT_SPACES";

tokio::task_local! {
    static ALLOWED: ();
}

/// Run `work` as if [`CONVERT`] were set.
pub async fn converting<F: Future>(work: F) -> F::Output {
    ALLOWED.scope((), work).await
}

/// Why nothing an earlier release wrote may be moved, unless it was asked for.
fn refusal() -> Option<String> {
    let asked = crate::invocation::var_os(CONVERT).is_some_and(|value| value == "1");
    let asked = asked || ALLOWED.try_with(|_| ()).is_ok();
    (!asked).then(|| {
        format!(
            "an earlier tonk wrote this, and this build is a trial that would convert it for \
             good, for everyone it is shared with. Nothing was changed. Set {CONVERT}=1 to \
             convert it, on a copy first"
        )
    })
}

/// The library in this binary, for a program that may be told to move nothing.
#[derive(Clone, Copy, Debug)]
pub struct Shipped;

#[async_trait]
impl Libraries for Shipped {
    async fn text(&self, source: &str) -> Result<String, String> {
        Libraries::text(&tonk_library::Bundled, source).await
    }

    fn held(&self) -> Option<String> {
        refusal()
    }
}

/// Refuse to open what is stored at `location` where an earlier release wrote
/// it, and move nothing of it: opening it is already a write, as its keys
/// leave it then.
pub async fn admit(location: &Location) -> Result<()> {
    let Some(refusal) = refusal() else {
        return Ok(());
    };
    let storage = Storage::<NativeSpace>::default();
    let stored = Subject::from(did!("local:storage"))
        .attenuate(storage_fx::Storage)
        .attenuate(location.clone())
        .load()
        .perform(&storage)
        .await;
    let credential = match stored {
        Ok(credential) => credential,
        Err(storage_fx::StorageError::NotFound(_)) => return Ok(()),
        Err(error) => return Err(error).context("failed to look at what is stored"),
    };

    // Its branches are read by a peer that is nobody's and is gone after:
    // opening the one whose they are writes.
    let aside = tempfile::tempdir().context("failed to make a directory to look from")?;
    let base = Directory::At(aside.path().to_string_lossy().into_owned());
    let (_, system) = tonk_account::peer::open_system::<NativeSpace>(base.clone()).await?;
    let key = Ed25519Signer::generate().await?;
    let state = Repository::from(key.did()).branch(ACCESS_BRANCH);
    let peer = Peer::new(key)
        .at(Location::new(base.clone(), "looks"))
        .base(base)
        .space(state)
        .with(storage.owned_by(system.did()))
        .grant(Allowance::storage(&system))
        .await?;
    let space = Repository::from(credential);
    for name in [MAIN_BRANCH, ACCESS_BRANCH] {
        let branch = space.branch(name).open().perform(&peer).await?;
        anyhow::ensure!(!branch.needs_migration(&peer).await?, refusal);
    }
    Ok(())
}

/// Refuse to go on with `profile` where an earlier release wrote it: it
/// opened as it was, for [`Shipped`] moved nothing of it.
pub async fn admit_profile(profile: &Peer<NativeSpace>) -> Result<()> {
    match (refusal(), profile.authority().await) {
        (Some(refusal), Err(CredentialError::NeedsMigration(_))) => anyhow::bail!(refusal),
        _ => Ok(()),
    }
}
