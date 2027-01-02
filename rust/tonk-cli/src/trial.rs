//! The trial's refusal ([`dialog_reactor::trial`]) as this program asks it.
//!
//! [`admit`] is asked before a space is opened and [`admit_profile`] before a
//! profile is, for opening one is a write already, and [`Shipped`] wherever a
//! branch would be moved: one that is joined by its link is written by an
//! earlier release too.

use anyhow::{Context as _, Result};
use async_trait::async_trait;
use dialog_capability::{Subject, did};
use dialog_credentials::Ed25519Signer;
use dialog_effects::storage::{self as storage_fx, Directory, Location, LocationExt as _};
use dialog_peer::{Allowance, Peer};
use dialog_reactor::{Libraries, trial};
use dialog_repository::{ACCESS_BRANCH, Repository};
use dialog_storage::provider::storage::{NativeSpace, Storage};
use dialog_varsig::Principal as _;
use tonk_account::MAIN_BRANCH;

tokio::task_local! {
    static ALLOWED: ();
}

/// Run `work` as if [`trial::CONVERT`] were set.
pub async fn converting<F: Future>(work: F) -> F::Output {
    ALLOWED.scope((), work).await
}

/// Why nothing an earlier release wrote may be moved, unless it was asked for.
fn refusal() -> Option<String> {
    let set = crate::invocation::var_os(trial::CONVERT);
    let asked = trial::converts(set.as_deref()) || ALLOWED.try_with(|_| ()).is_ok();
    (!asked).then(|| trial::refusal(Shipped.asking()))
}

/// The library in this binary, for a program that may be told to move nothing.
#[derive(Clone, Copy, Debug)]
pub struct Shipped;

#[async_trait]
impl Libraries for Shipped {
    async fn text(&self, source: &str) -> Result<String, String> {
        Libraries::text(&tonk_library::Bundled, source).await
    }

    fn converts(&self, asked: &trial::Asked) -> bool {
        trial::moves_unasked(asked) || refusal().is_none()
    }

    fn asking(&self) -> &str {
        "Ask the person it belongs to before you migrate it: `tonk migrate space` does that for a \
         space, `tonk migrate account` for an account. A script sets TONK_CONVERT_SPACES=1"
    }
}

/// [`admit`] of the profile at `location`. A release opens it: what is on this
/// device alone is moved with that, and an account is asked about after.
pub async fn admit_profile(location: &Location) -> Result<()> {
    if trial::build() == trial::Build::Release || refusal().is_none() {
        return Ok(());
    }
    admit(&home_of(location).await?).await
}

/// Whether the profile at `location` is one of an earlier release that this
/// program was not asked to move.
pub(crate) async fn holds_profile(location: &Location) -> Result<bool> {
    Ok(refusal().is_some() && is_earlier(&home_of(location).await?).await?)
}

/// Where the space of the profile at `location` is: it is kept under its DID,
/// and only one of long ago under its name.
async fn home_of(location: &Location) -> Result<Location> {
    let storage = Storage::<NativeSpace>::default();
    let home = tonk_account::peer::find_home(location, &location.directory, &storage);
    home.await.context("failed to look for the profile")
}

/// Refuse to open what is stored at `location` where an earlier release wrote
/// it, and move nothing of it: opening it is already a write, as its keys
/// leave it then. A release opens one to read it, and what would write to it is
/// refused where its branch is opened ([`Shipped`]).
pub async fn admit(location: &Location) -> Result<()> {
    match refusal().filter(|_| trial::build() == trial::Build::Trial) {
        Some(refusal) if is_earlier(location).await? => Err(anyhow::Error::msg(refusal)),
        _ => Ok(()),
    }
}

/// Whether an earlier release wrote what is stored at `location`.
async fn is_earlier(location: &Location) -> Result<bool> {
    let storage = Storage::<NativeSpace>::default();
    let stored = Subject::from(did!("local:storage"))
        .attenuate(storage_fx::Storage)
        .attenuate(location.clone())
        .load()
        .perform(&storage)
        .await;
    let credential = match stored {
        Ok(credential) => credential,
        Err(storage_fx::StorageError::NotFound(_)) => return Ok(false),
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
        if trial::is_unconverted(&branch, &peer).await? {
            return Ok(true);
        }
    }
    Ok(false)
}
