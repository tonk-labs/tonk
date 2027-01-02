//! Going back to what a profile was before tonk 0.6 migrated it.
//!
//! 0.6 migrates a profile and keeps the head it had as a branch of its own,
//! `main-before-0.6-…`. This release reads that one, and not the migrated. Where
//! it takes the place of 0.6, it puts the head back, and keeps the migrated one
//! in the same way, as `main-after-0.6-…`, for when 0.6 returns.

use dialog_capability::{Provider, Subject};
use dialog_common::ConditionalSync;
use dialog_corpus::history::HistoryError;
use dialog_effects::memory::prelude::CellScope;
use dialog_effects::memory::{List, MemoryError, Publish, Resolve, prelude::*};
use dialog_effects::prelude::*;
use dialog_repository::Revision;
use dialog_varsig::Did;

/// The variable that has the command line go back. It can stand beside a 0.6
/// on the same device, which would migrate the profile again each time, so it
/// does not go back by itself as the browser does.
pub const GO_BACK: &str = "TONK_GO_BACK";

/// The cell that holds the head of a branch.
const HEAD: &str = "revision";

/// The branch that lists the branches of a space, on this device alone. None
/// of them opens where this release can't read it.
pub const LIST: &str = "meta";

/// The cell beside it that says up to which head the rules that write ran.
const RAN: &str = "induction";

/// Whether this program puts a profile back: one on the site does, where the
/// release that is served is the only one there.
pub fn goes_back() -> bool {
    cfg!(target_arch = "wasm32") || std::env::var_os(GO_BACK).is_some_and(|value| value == "1")
}

/// The branch that 0.6 keeps on a server of what `branch` there was before it
/// migrated it: one for every device.
pub fn kept_there(branch: &str) -> String {
    format!("{branch}-before-0.6")
}

/// The cell `name` of `branch` in the space `home`.
fn cell(home: &Did, branch: &str, name: &str) -> CellScope {
    let space = format!("branch/{branch}");
    CellScope::new(Subject::from(home.clone()), space, name)
}

/// The cell that holds the head of `branch` in the space `home`.
fn head(home: &Did, branch: &str) -> CellScope {
    cell(home, branch, HEAD)
}

/// The latest of the branches that 0.6 kept of what `branch` of `home` was
/// before it migrated it, and its head. `None` where it kept none that this
/// release reads.
///
/// # Errors
///
/// What kept a cell from being read.
pub async fn kept<Env>(
    home: &Did,
    branch: &str,
    env: &Env,
) -> Result<Option<(String, Vec<u8>)>, MemoryError>
where
    Env: Provider<List> + Provider<Resolve> + ConditionalSync,
{
    let listed = Subject::from(home.clone()).reader().memory();
    let listed = listed.space("branch").list().perform(env).await?;
    let prefix = format!("{branch}-before-0.6-");
    let mut latest: Option<(Revision, String, Vec<u8>)> = None;
    for path in listed {
        let Some(name) = path.strip_suffix(&format!("/{HEAD}")) else {
            continue;
        };
        if !name.starts_with(&prefix) {
            continue;
        }
        let Some(held) = head(home, name).resolve().perform(env).await? else {
            continue;
        };
        let Ok(revision) = serde_ipld_dagcbor::from_slice::<Revision>(&held.content) else {
            continue;
        };
        if revision.readable().is_err() {
            continue;
        }
        if latest
            .as_ref()
            .is_none_or(|(latest, ..)| latest.edition < revision.edition)
        {
            latest = Some((revision, name.to_owned(), held.content));
        }
    }
    Ok(latest.map(|(_, name, head)| (name, head)))
}

/// Put the head that `branch` of `home` had before 0.6 migrated it back in its
/// place. Whether there was one to put back: `false`, and nothing written,
/// where this release reads the head that stands, or 0.6 kept none.
///
/// # Errors
///
/// What kept a cell from being read or written. The migrated head is kept
/// under its other name before anything takes its place.
pub async fn put_back<Env>(home: &Did, branch: &str, env: &Env) -> Result<bool, MemoryError>
where
    Env: Provider<List> + Provider<Resolve> + Provider<Publish> + ConditionalSync,
{
    let head = |name: &str| head(home, name);
    let Some(migrated) = head(branch).resolve().perform(env).await? else {
        return Ok(false);
    };
    if !is_newer(&migrated.content) {
        return Ok(false);
    }
    let Some((_, before)) = kept(home, branch, env).await? else {
        return Ok(false);
    };
    let after = blake3::hash(&migrated.content).to_hex();
    let after = format!("{branch}-after-0.6-{}", &after[..16]);
    let stored = head(&after)
        .publish(migrated.content, None)
        .perform(env)
        .await;
    match stored {
        // It was kept before, by a try that ended here.
        Ok(_) | Err(MemoryError::VersionMismatch { .. }) => {}
        Err(error) => return Err(error),
    }
    // The rules ran up to a head of 0.6, which this release can't read either,
    // and then no commit gets through. They had run up to the one put back.
    let ran = cell(home, branch, RAN);
    if let Some(held) = ran.resolve().perform(env).await? {
        ran.publish(before.clone(), Some(held.version))
            .perform(env)
            .await?;
    }
    head(branch)
        .publish(before, Some(migrated.version))
        .perform(env)
        .await?;
    Ok(true)
}

/// Whether a later release wrote `head`, and this one can't read it.
fn is_newer(head: &[u8]) -> bool {
    match serde_ipld_dagcbor::from_slice::<Revision>(head) {
        Ok(revision) => matches!(
            revision.readable(),
            Err(HistoryError::NewerFormat { .. } | HistoryError::UnknownField { .. })
        ),
        Err(_) => false,
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use crate::peer::{Upgrade, open_peer, open_system};
    use dialog_effects::storage::{Directory, Location};
    use dialog_peer::{Peer, PeerSpace, StepFuture};
    use dialog_repository::{ACCESS_BRANCH, Branch};
    use dialog_storage::provider::storage::{NativeSpace, Storage};
    use dialog_varsig::Principal as _;
    use ipld_core::ipld::Ipld;

    /// Nothing to move: these profiles are written by this release.
    struct Keep;

    impl<S: PeerSpace> Upgrade<S> for Keep {
        fn upgrade<'a>(&'a self, _: &'a Branch, _: &'a Peer<S>) -> StepFuture<'a> {
            Box::pin(async { Ok(()) })
        }
    }

    /// `head` as a later release writes it: at a format level that this one
    /// does not read.
    fn migrated(head: &[u8]) -> anyhow::Result<Vec<u8>> {
        let Ipld::Map(mut fields) = serde_ipld_dagcbor::from_slice(head)? else {
            anyhow::bail!("a head is a map");
        };
        fields.insert("format".into(), Ipld::Bytes(vec![1, 1, 9]));
        Ok(serde_ipld_dagcbor::to_vec(&Ipld::Map(fields))?)
    }

    /// A profile that 0.6 migrated does not open here. Put back, it opens as
    /// what it was, and the migrated head is kept. Where nothing was kept, or
    /// nothing was migrated, nothing is written.
    #[dialog_common::test]
    async fn it_puts_back_what_a_profile_was() -> anyhow::Result<()> {
        let temp = tempfile::tempdir()?;
        let directory = Directory::At(temp.path().to_string_lossy().into_owned());
        let location = Location::new(directory.clone(), "person");
        let (credentials, system) = open_system::<NativeSpace>(directory.clone()).await?;
        let open = async |storage: Storage<NativeSpace>| {
            let (place, base) = (location.clone(), directory.clone());
            open_peer(place, base, storage, &credentials, &system, true, &Keep).await
        };
        let fresh = || Storage::<NativeSpace>::default().owned_by(system.did());

        let storage = fresh();
        let peer = open(storage.clone()).await?;
        let (home, revision) = (peer.did(), peer.state().revision());
        assert!(revision.is_some(), "a profile holds what onboarding wrote");
        drop(peer);
        let head = |name: &str| {
            let space = format!("branch/{name}");
            CellScope::new(Subject::from(home.clone()), space, HEAD)
        };
        let main = head(ACCESS_BRANCH);

        // This release reads the head that stands.
        assert!(!put_back(&home, ACCESS_BRANCH, &storage).await?);

        let old = main.resolve().perform(&storage).await?.expect("a head");
        let new = migrated(&old.content)?;
        main.publish(new.clone(), Some(old.version))
            .perform(&storage)
            .await?;
        let ran = cell(&home, ACCESS_BRANCH, RAN);
        let held = ran.resolve().perform(&storage).await?;
        ran.publish(new.clone(), held.map(|held| held.version))
            .perform(&storage)
            .await?;
        let refused = open(fresh())
            .await
            .map(drop)
            .expect_err("a later release's head");
        assert!(refused.to_string().contains("format"), "{refused}");

        // Nothing was kept, so nothing is written.
        assert!(!put_back(&home, ACCESS_BRANCH, &storage).await?);
        let held = main.resolve().perform(&storage).await?.expect("a head");
        assert_eq!(held.content, new);

        let kept = head(&format!("{ACCESS_BRANCH}-before-0.6-0123456789abcdef"));
        kept.publish(old.content.clone(), None)
            .perform(&storage)
            .await?;
        assert!(put_back(&home, ACCESS_BRANCH, &storage).await?);
        let peer = open(fresh()).await?;
        assert_eq!(peer.state().revision(), revision);
        let held = ran.resolve().perform(&storage).await?.expect("a head");
        assert_eq!(held.content, old.content);

        let after = blake3::hash(&new).to_hex();
        let after = head(&format!("{ACCESS_BRANCH}-after-0.6-{}", &after[..16]));
        let held = after.resolve().perform(&storage).await?.expect("a head");
        assert_eq!(held.content, new);
        assert!(!put_back(&home, ACCESS_BRANCH, &storage).await?);
        Ok(())
    }
}
