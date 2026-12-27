//! [`BranchReference`] — chain handle for a branch.
//!
//! Pure description: holds the branch name by reference plus the
//! parent [`RepositoryReference`]. Nothing touches dialog handles
//! until `.acquire(&env)` is called or a leaf effect is
//! `.perform(&env)`d.

use std::sync::Arc;

use dialog_query::ConceptQuery;

use dialog_common::ConditionalSend;
use dialog_corpus::Exporter;
use dialog_repository::Importer;

use crate::env::{BranchOpenProvider, CommitProvider, LoadProvider};
use crate::error::ReactorError;
use crate::export::Export;
use crate::import::Import;
use crate::overlay::OverlayBuilder;
use crate::pull::Pull;
use crate::push::Push;
use crate::query::QueryEffect;
use crate::subscribe::Subscribe;
use crate::transaction::TransactionBuilder;
use crate::{BranchSession, BranchState, RepositoryReference};

/// Names a branch within a repository. Acquire the underlying
/// handle with [`Self::acquire`] or chain to a leaf effect.
#[derive(Clone, Copy)]
pub struct BranchReference<'a> {
    /// The parent repository handle.
    pub repository: RepositoryReference<'a>,
    /// Branch name within the repository.
    pub name: &'a str,
}

/// What [`BranchReference::migrate_once`] moved.
#[derive(Debug, Clone, Default)]
pub struct Upgraded {
    /// The revision the storage rewrite published: the head's tree laid
    /// out in the number band this release writes.
    pub storage: Option<dialog_repository::Revision>,
    /// The attribute and concept definitions written again.
    pub definitions: tonk_schema::upgrade::DefinitionsUpgraded,
    /// The rules re-installed.
    pub rules: dialog_repository::RulesUpgraded,
}

/// Move what an earlier release stored in `branch` to the shape this
/// release reads and writes, if its head is laid out the earlier way: the
/// dialog's own migration ([`Branch::migration`]), with the attribute and
/// concept definitions recorded the earlier way moved in it
/// ([`tonk_schema::upgrade::stage_definitions`]). `None` when nothing an
/// earlier release wrote is left ([`Branch::needs_migration`]).
///
/// For a write into a branch opened outside the reactor (a meta branch a
/// repository route records into, a blob import, the CLI's account branch),
/// which the gate in [`BranchReference::migrate_once`] does not cover: a
/// commit into a tree laid out the earlier way is refused, so run this
/// first. Through the reactor, prefer `migrate_once`, which also runs once
/// per process and tells pages that the upgrade is taking place.
///
/// [`Branch::migration`]: dialog_repository::Branch::migration
/// [`Branch::needs_migration`]: dialog_repository::Branch::needs_migration
pub async fn migrate<Env>(
    branch: &dialog_repository::Branch,
    env: &Env,
) -> Result<Option<Upgraded>, ReactorError>
where
    Env: LoadProvider + BranchOpenProvider + CommitProvider,
{
    if !needs_upgrade(branch, env).await? {
        return Ok(None);
    }
    migrate_branch(branch, env).await.map(Some)
}

/// Whether `branch` holds anything an earlier release wrote that this one
/// reads otherwise: what dialog has to migrate before it takes a commit,
/// which this replica's own record says, or a definition under an earlier
/// identity.
async fn needs_upgrade<Env>(
    branch: &dialog_repository::Branch,
    env: &Env,
) -> Result<bool, ReactorError>
where
    Env: LoadProvider + BranchOpenProvider + CommitProvider,
{
    Ok(branch.needs_migration(env).await?
        || tonk_schema::upgrade::has_legacy_definitions(branch, env)
            .await
            .map_err(|reason| ReactorError::Upgrade { reason })?)
}

/// The migration, unconditionally: dialog's own, with the definitions moved
/// in it, published as one move of the head. A branch dialog has nothing to
/// migrate on moves its definitions in a commit.
async fn migrate_branch<Env>(
    branch: &dialog_repository::Branch,
    env: &Env,
) -> Result<Upgraded, ReactorError>
where
    Env: LoadProvider + BranchOpenProvider + CommitProvider,
{
    let upgrade = |reason: String| ReactorError::Upgrade { reason };
    let begun = if branch.needs_migration(env).await? {
        branch.migration().perform(env).await?
    } else {
        None
    };
    let Some(migration) = begun else {
        return Ok(Upgraded {
            definitions: tonk_schema::upgrade::upgrade_definitions(branch, env)
                .await
                .map_err(upgrade)?,
            ..Upgraded::default()
        });
    };
    let encoding = branch.storage_encoding(env).await?;
    let (definitions, batch) =
        tonk_schema::upgrade::stage_definitions(branch, migration.batch, env)
            .await
            .map_err(upgrade)?;
    let migrated = batch.migrate().perform(env).await?;
    Ok(Upgraded {
        storage: migrated
            .revision
            .filter(|_| encoding != Some(dialog_corpus::NUMBER_BAND)),
        definitions,
        rules: migrated.rules,
    })
}

/// The whole migration, as the [`Upgrade`] a profile is opened with.
///
/// A profile's state branch is its account branch, which keeps the
/// profile library's definitions, and onboarding writes it directly when
/// the profile opens. Moving only its storage there would leave the later
/// [`migrate`] gate, which asks only about storage, nothing to do, and
/// the definitions under their earlier identities. So this moves the
/// branch when its storage or any of its definitions is in the earlier
/// form, and a move an earlier open left half done is finished.
///
/// [`Upgrade`]: tonk_account::peer::Upgrade
pub struct ProfileUpgrade;

impl<S> tonk_account::peer::Upgrade<S> for ProfileUpgrade
where
    S: dialog_peer::PeerSpace,
    dialog_peer::Peer<S>: LoadProvider + BranchOpenProvider + CommitProvider,
{
    fn upgrade<'a>(
        &'a self,
        branch: &'a dialog_repository::Branch,
        peer: &'a dialog_peer::Peer<S>,
    ) -> dialog_peer::StepFuture<'a> {
        Box::pin(async move {
            let failed = |error: ReactorError| dialog_peer::PeerError::Upgrade(error.to_string());
            let needed = needs_upgrade(branch, peer).await.map_err(failed)?;
            if !needed {
                return Ok(());
            }
            migrate_branch(branch, peer)
                .await
                .map(|_| ())
                .map_err(failed)
        })
    }
}

/// Move every subscription waiting on this branch out of the reactor's
/// waiting room and onto the live [`BranchState`].
///
/// This is the whole hand-off. A page that subscribed before the repo
/// (or the branch) existed was answered with the empty set and kept its
/// stream open; adopting its sender here means the very next poll
/// delivers real rows into that same stream. Nothing polls and nothing
/// retries — the branch coming into existence IS the event, so a space
/// joined in another tab and a branch created later behave identically.
///
/// A no-op, and just one map lookup, when nothing was waiting.
fn adopt_waiting(reference: &BranchReference<'_>, state: &Arc<BranchState>, name: &str) {
    let reactor = reference.reactor();
    let repo = reference.repository.name();
    reactor.adopt_pending(repo, name, state);
}

impl<'a> BranchReference<'a> {
    /// Resolve and cache the underlying branch. Returns a
    /// [`BranchSession`] carrying the dialog handle and the
    /// subscription state for this branch — operations on it
    /// don't have to round-trip through the reactor.
    pub async fn acquire<Env>(&self, env: &Env) -> Result<BranchSession, ReactorError>
    where
        Env: LoadProvider + BranchOpenProvider,
    {
        let name = self.name;

        // Resolve the repo entry (may open the repository).
        let repository = self.repository.acquire(env).await?;

        // Fast path: branch already cached. Still drains the waiting
        // room — a subscriber can register while the branch is absent
        // and the branch appear via a DIFFERENT path (another request
        // acquiring it first), so the cached case is a real arrival too.
        let cached = {
            let branches = repository.branches().read();
            branches.get(name).cloned()
        };
        if let Some(state) = cached {
            adopt_waiting(self, &state, name);
            return Ok(BranchSession { state });
        }

        // Open the branch, and the stack every commit on it goes
        // through, outside the lock — both are async.
        let branch = repository
            .repository()
            .branch(name)
            .open()
            .perform(env)
            .await
            .map_err(|e| ReactorError::BranchNotFound {
                repo: self.repository.name().to_owned(),
                branch: name.to_owned(),
                reason: e.to_string(),
            })?;
        let stack = branch.stack().perform(env).await?;

        let state = {
            let mut branches = repository.branches().write();
            let entry = branches
                .entry(name.to_owned())
                .or_insert_with(|| Arc::new(BranchState::new(branch, stack)));
            Arc::clone(entry)
        };

        adopt_waiting(self, &state, name);
        Ok(BranchSession { state })
    }

    /// Move what an earlier release stored to the shape this one reads
    /// and writes, once for each time such a head reaches the branch: the
    /// migration of [`migrate`], under the branch's transactor lock, as a
    /// commit does, so a write that reaches the branch meanwhile waits for
    /// it.
    ///
    /// Gated on which release wrote the head ([`Branch::needs_migration`]),
    /// which every call asks: a pull can bring such a head after the branch
    /// has moved. A second caller during the migration waits
    /// for it and then returns `None`. A failed migration runs again at the
    /// next commit and after the next pull that succeeds, and not on a
    /// read: a cause like an unreachable remote would otherwise repeat on
    /// every one. Schedules a poll when it commits.
    ///
    /// Every commit through the reactor runs this first (see
    /// [`crate::transaction::Commit`]), since a commit into a tree laid
    /// out the earlier way is refused; a read does not need it, and the
    /// worker's query route runs it to tell the page what is happening.
    ///
    /// [`Branch::needs_migration`]: dialog_repository::Branch::needs_migration
    pub async fn migrate_once<Env>(&self, env: &Env) -> Result<Option<Upgraded>, ReactorError>
    where
        Env: LoadProvider + BranchOpenProvider + CommitProvider,
    {
        let session = self.acquire(env).await?;
        let branch = &session.state.branch;
        // Dialog is asked every time: a pull can bring a head an earlier
        // release wrote, also one made on the branch itself and not
        // through the reactor, and the answer comes from local records.
        // What is kept is that no definition is left to move, which takes
        // a scan of them.
        let needs_migration = || async {
            if branch.needs_migration(env).await? {
                return Ok::<_, ReactorError>(true);
            }
            if session.state.is_current() {
                return Ok(false);
            }
            let needed = needs_upgrade(branch, env).await?;
            if !needed {
                session.state.mark_current();
            }
            Ok(needed)
        };
        // Without the lock first: a branch already moved, or one with
        // nothing to move, is the common case, and a read that only
        // asks must not wait on a writer holding the lock.
        if session.state.migration_claimed() || !needs_migration().await? {
            return Ok(None);
        }
        // Under the lock: a caller arriving while the migration runs
        // waits here, and then finds it has run.
        let _transacting = session.state.transactor().lock().await;
        if session.state.migration_claimed() || !needs_migration().await? {
            return Ok(None);
        }
        // Claimed only now: a branch with nothing to move stays open to a
        // later head that has.
        session.state.claim_migration();
        session.state.set_migrating(true);
        let outcome = migrate_branch(branch, env).await;
        session.state.set_migrating(false);
        let upgraded = outcome.inspect_err(|_| session.state.fail_migration())?;
        session.state.reopen_migration();
        self.reactor().schedule_poll(Arc::clone(&session.state));
        Ok(Some(upgraded))
    }

    /// Whether [`migrate_once`](Self::migrate_once) would move anything,
    /// or is moving it now: the branch's head is laid out the way an
    /// earlier release wrote and nothing has migrated it yet in this
    /// process. One root read when the branch is open; `false` once the
    /// migration has run. A page reads this to show that an upgrade is
    /// taking place before it waits for its rows.
    pub async fn migration_pending<Env>(&self, env: &Env) -> Result<bool, ReactorError>
    where
        Env: LoadProvider + BranchOpenProvider + CommitProvider,
    {
        let session = self.acquire(env).await?;
        if session.state.is_migrating() {
            return Ok(true);
        }
        if session.state.migration_claimed() {
            return Ok(false);
        }
        if session.state.is_current() {
            return Ok(session.state.branch.needs_migration(env).await?);
        }
        needs_upgrade(&session.state.branch, env).await
    }

    /// The reactor that owns this branch's cache — so leaf effects can
    /// schedule a poll on the affected branch instead of polling inline.
    pub(crate) fn reactor(&self) -> &'a crate::Reactor {
        self.repository.reactor()
    }

    /// Open or attach to a standing subscription for `query`.
    pub fn subscribe(self, query: ConceptQuery) -> Subscribe<'a> {
        Subscribe::new(self, query)
    }

    /// Read `query` once and return the projected conclusions. The
    /// non-streaming counterpart to [`Self::subscribe`] — no
    /// subscriber is registered on the branch.
    pub fn query(self, query: ConceptQuery) -> QueryEffect<'a> {
        QueryEffect::new(self, query)
    }

    /// Begin a transaction. Chain `.assert(…)` / `.retract(…)`,
    /// then `.commit().perform(&op)` to apply atomically. Commit
    /// re-polls every subscription on the branch so changed query
    /// results fan out without callers having to remember.
    pub fn transaction(self) -> TransactionBuilder<'a> {
        TransactionBuilder::new(self)
    }

    /// Begin a **session-overlay** write — the ephemeral counterpart to
    /// [`Self::transaction`]. Chain `.assert(…)` / `.retract(…)`, then
    /// `.write().perform(&op)`. The changes land in the in-memory overlay
    /// (never committed, never replicated) and, like a commit, schedule a poll
    /// so subscribers see the change — callers don't drive the poll themselves.
    pub fn overlay(self) -> OverlayBuilder<'a> {
        OverlayBuilder::new(self)
    }

    /// Pull from upstream. On success, subscriptions re-poll.
    pub fn pull(self, download: dialog_repository::Download) -> Pull<'a> {
        Pull::new(self, download)
    }

    /// Push to upstream. No re-poll — push doesn't change local
    /// branch state.
    pub fn push(self) -> Push<'a> {
        Push::new(self)
    }

    /// Stream every artifact on the branch into `exporter`. Chain
    /// `.perform(&op)`. Read-only — no re-poll.
    pub fn export<E: Exporter>(self, exporter: E) -> Export<'a, E> {
        Export::new(self, exporter)
    }

    /// Commit every artifact `importer` yields as an assertion, in
    /// one transaction. Chain `.perform(&op)`. Re-polls every
    /// subscription on the branch so changed results fan out, the
    /// same way a transaction commit does.
    pub fn import<I: Importer + Unpin + ConditionalSend>(self, importer: I) -> Import<'a, I> {
        Import::new(self, importer)
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::ProfileUpgrade;
    use dialog_capability::Principal as _;
    use dialog_corpus::{Cardinality, Entity, Relation, Statement, Update, Value};
    use dialog_effects::storage::{Directory, Location};
    use dialog_peer::{Peer, PeerError, StepFuture};
    use dialog_repository::{Branch, Repository};
    use dialog_storage::provider::storage::{NativeSpace, Storage};
    use std::sync::atomic::{AtomicBool, Ordering};
    use tonk_account::peer::{Upgrade, open_peer, open_system};

    /// A claim by its raw relation, as the earlier release recorded
    /// definitions.
    struct Raw {
        the: Relation,
        of: Entity,
        is: Value,
    }

    impl Statement for Raw {
        fn assert(self, update: &mut impl Update) {
            update.associate(self.the, self.of, self.is, Cardinality::One);
        }

        fn retract(self, update: &mut impl Update) {
            update.dissociate(self.the, self.of, self.is);
        }
    }

    /// Open the profile `tonk` kept in `directory`, moving its state with
    /// `upgrade`.
    async fn open(
        directory: &Directory,
        upgrade: &dyn Upgrade<NativeSpace>,
    ) -> anyhow::Result<Peer<NativeSpace>> {
        let (credentials, system) = open_system::<NativeSpace>(directory.clone()).await?;
        Ok(open_peer(
            Location::new(directory.clone(), "tonk"),
            directory.clone(),
            Storage::<NativeSpace>::default().owned_by(system.did()),
            &credentials,
            &system,
            true,
            upgrade,
        )
        .await?)
    }

    /// Leave in `directory` a profile as an earlier release wrote it: a
    /// library definition recorded that release's way, on a branch laid
    /// out before the number band.
    async fn write_earlier_profile(directory: &Directory) -> anyhow::Result<()> {
        write_earlier_profile_with(directory, 0).await
    }

    /// The same, with `notes` more facts.
    async fn write_earlier_profile_with(directory: &Directory, notes: usize) -> anyhow::Result<()> {
        let peer = open(directory, &ProfileUpgrade).await?;
        let attribute: dialog_query::AttributeDescriptor = serde_json::from_value(
            serde_json::json!({ "the": "xyz.tonk.note/title", "as": "text:" }),
        )?;
        let earlier: Entity = dialog_query::migration::attribute_uri_v0(&attribute).parse()?;
        let mut transaction = peer.state().transaction();
        for (the, is) in [
            ("db.attribute/id", "xyz.tonk.note/title"),
            ("db.attribute/type", "Text"),
            ("db.attribute/cardinality", "one"),
        ] {
            transaction = transaction.assert(Raw {
                the: the.parse()?,
                of: earlier.clone(),
                is: Value::String(is.into()),
            });
        }
        for note in 0..notes {
            transaction = transaction.assert(Raw {
                the: "xyz.tonk.note/title".parse()?,
                of: format!("note:earlier-{note}").parse()?,
                is: Value::String(format!("the title of the earlier note {note}")),
            });
        }
        transaction.commit().publish().perform(&peer).await?;
        peer.state().rekey_storage(0).perform(&peer).await?;
        Ok(())
    }

    /// Whether `peer`'s state branch is wholly in this release's form.
    async fn assert_moved(peer: &Peer<NativeSpace>) -> anyhow::Result<()> {
        assert!(!peer.state().needs_migration(peer).await?);
        let left = tonk_schema::upgrade::upgrade_definitions(peer.state(), peer)
            .await
            .map_err(anyhow::Error::msg)?;
        assert!(
            left.is_empty(),
            "the definitions were upgraded when the profile opened: {left:?}"
        );
        Ok(())
    }

    /// Moves the branch through a handle of its own, as another process
    /// opening the same profile does, and then loses its own commit once.
    struct Raced(AtomicBool);

    impl Upgrade<NativeSpace> for Raced {
        fn upgrade<'a>(
            &'a self,
            branch: &'a Branch,
            peer: &'a Peer<NativeSpace>,
        ) -> StepFuture<'a> {
            Box::pin(async move {
                if self.0.swap(true, Ordering::SeqCst) {
                    return ProfileUpgrade.upgrade(branch, peer).await;
                }
                let other = Repository::from(peer.did())
                    .branch(branch.name())
                    .open()
                    .perform(peer)
                    .await
                    .map_err(|error| PeerError::Upgrade(error.to_string()))?;
                ProfileUpgrade.upgrade(&other, peer).await?;
                Err(PeerError::Upgrade("version mismatch".into()))
            })
        }
    }

    /// Rewrites the storage and then fails, as a move interrupted after
    /// the rewrite does.
    struct Stranded;

    impl Upgrade<NativeSpace> for Stranded {
        fn upgrade<'a>(
            &'a self,
            branch: &'a Branch,
            peer: &'a Peer<NativeSpace>,
        ) -> StepFuture<'a> {
            Box::pin(async move {
                branch
                    .migrate_storage()
                    .perform(peer)
                    .await
                    .map_err(|error| PeerError::Upgrade(error.to_string()))?;
                Err(PeerError::Upgrade("the definitions did not move".into()))
            })
        }
    }

    /// A profile an earlier release wrote keeps library definitions on its
    /// state branch in that release's form. Opening it moves the storage
    /// and the definitions together, so the later storage-gated
    /// [`super::migrate`] finding nothing to do leaves nothing behind.
    #[dialog_common::test]
    async fn it_upgrades_the_definitions_of_a_profile_an_earlier_release_wrote()
    -> anyhow::Result<()> {
        let temp = tempfile::tempdir()?;
        let directory = Directory::At(temp.path().to_string_lossy().into_owned());
        write_earlier_profile(&directory).await?;

        assert_moved(&open(&directory, &ProfileUpgrade).await?).await
    }

    /// A move that rewrites the storage and then fails leaves a branch the
    /// storage gate no longer flags. The profile opens all the same, with
    /// the definitions still left, and the next open finishes the move.
    #[dialog_common::test]
    async fn it_finishes_a_move_an_earlier_open_left_half_done() -> anyhow::Result<()> {
        let temp = tempfile::tempdir()?;
        let directory = Directory::At(temp.path().to_string_lossy().into_owned());
        write_earlier_profile(&directory).await?;

        let peer = open(&directory, &Stranded).await?;
        assert!(super::needs_upgrade(peer.state(), &peer).await?);
        drop(peer);

        assert_moved(&open(&directory, &ProfileUpgrade).await?).await
    }

    /// Fails without moving anything, as a move that needs what is out of
    /// reach does.
    struct OutOfReach;

    impl Upgrade<NativeSpace> for OutOfReach {
        fn upgrade<'a>(
            &'a self,
            _branch: &'a Branch,
            _peer: &'a Peer<NativeSpace>,
        ) -> StepFuture<'a> {
            Box::pin(async { Err(PeerError::Upgrade("out of reach".into())) })
        }
    }

    /// Every block file under `root`, by its path.
    fn blocks(root: &std::path::Path) -> std::io::Result<Vec<std::path::PathBuf>> {
        let mut found = Vec::new();
        for entry in std::fs::read_dir(root)? {
            let path = entry?.path();
            if path.is_dir() {
                found.extend(blocks(&path)?);
            } else if path.components().any(|part| part.as_os_str() == "archive") {
                found.push(path);
            }
        }
        Ok(found)
    }

    /// A profile whose move fails opens and reads. A save says why it is
    /// refused, and once what the move needs is back, the next save runs
    /// the move and goes through, in the same process.
    #[dialog_common::test]
    async fn it_moves_at_a_later_save_what_failed_to_move_before() -> anyhow::Result<()> {
        let temp = tempfile::tempdir()?;
        let directory = Directory::At(temp.path().to_string_lossy().into_owned());
        // Enough that the root, which opening reads, is not the whole tree.
        write_earlier_profile_with(&directory, 2_000).await?;

        let peer = open(&directory, &OutOfReach).await?;
        let reactor = crate::Reactor::new(peer.credential().clone());
        let name = peer.state().name().to_owned();
        let state = || reactor.profile_repository().branch(&name);
        let note = |entity: &str| -> anyhow::Result<Raw> {
            Ok(Raw {
                the: "xyz.tonk.note/title".parse()?,
                of: entity.parse()?,
                is: Value::String("kept".into()),
            })
        };

        // Reads the root, which says that the branch has to move.
        assert!(state().migration_pending(&peer).await?);

        let head = state().acquire(&peer).await?.handle().revision();
        let hidden = blocks(temp.path())?;
        assert!(!hidden.is_empty());
        for path in &hidden {
            std::fs::rename(path, path.with_extension("hidden"))?;
        }
        for attempt in ["note:1", "note:2"] {
            let refused = state()
                .transaction()
                .assert(note(attempt)?)
                .commit()
                .perform(&peer)
                .await;
            let Err(error) = refused else {
                panic!("a save waits for the move");
            };
            // The block that is missing, and not that a move is due.
            assert!(
                matches!(
                    error,
                    crate::ReactorError::Commit(dialog_repository::CommitError::Fact(_))
                ),
                "{error:?}"
            );
        }

        assert_eq!(state().acquire(&peer).await?.handle().revision(), head);

        for path in &hidden {
            std::fs::rename(path.with_extension("hidden"), path)?;
        }
        state()
            .transaction()
            .assert(note("note:3")?)
            .commit()
            .perform(&peer)
            .await?;
        assert!(!state().migration_pending(&peer).await?);
        drop(reactor);
        drop(peer);

        assert_moved(&open(&directory, &ProfileUpgrade).await?).await
    }

    /// A head an earlier release wrote can reach a branch that has moved, on
    /// the branch itself and not through the reactor, as a pull of the
    /// command line does. The next save moves the branch again.
    #[dialog_common::test]
    async fn it_moves_again_what_reaches_a_moved_branch_beside_the_reactor() -> anyhow::Result<()> {
        let temp = tempfile::tempdir()?;
        let directory = Directory::At(temp.path().to_string_lossy().into_owned());
        write_earlier_profile(&directory).await?;

        let peer = open(&directory, &OutOfReach).await?;
        let reactor = crate::Reactor::new(peer.credential().clone());
        let name = peer.state().name().to_owned();
        let state = || reactor.profile_repository().branch(&name);
        assert!(state().migrate_once(&peer).await?.is_some());
        assert!(state().migrate_once(&peer).await?.is_none());
        assert!(!state().migration_pending(&peer).await?);

        let session = state().acquire(&peer).await?;
        session.handle().rekey_storage(0).perform(&peer).await?;
        assert!(state().migration_pending(&peer).await?);

        state()
            .transaction()
            .assert(Raw {
                the: "xyz.tonk.note/title".parse()?,
                of: "note:1".parse()?,
                is: Value::String("kept".into()),
            })
            .commit()
            .perform(&peer)
            .await?;
        assert!(!state().migration_pending(&peer).await?);
        Ok(())
    }

    /// Two processes opening a profile an earlier release wrote both find
    /// it needing to move, and only one move lands. The other opens the
    /// moved profile instead of failing.
    #[dialog_common::test]
    async fn it_opens_a_profile_another_process_migrated_first() -> anyhow::Result<()> {
        let temp = tempfile::tempdir()?;
        let directory = Directory::At(temp.path().to_string_lossy().into_owned());
        write_earlier_profile(&directory).await?;

        let peer = open(&directory, &Raced(AtomicBool::new(false))).await?;
        assert_moved(&peer).await?;
        peer.secrets()
            .site("tonk-after-race-v1")
            .save(b"kept".to_vec())
            .perform(&peer)
            .await?;
        Ok(())
    }
}
