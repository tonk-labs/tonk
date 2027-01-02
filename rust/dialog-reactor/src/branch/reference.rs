//! [`BranchReference`] — chain handle for a branch.
//!
//! Pure description: holds the branch name by reference plus the
//! parent [`RepositoryReference`]. Nothing touches dialog handles
//! until `.acquire(&env)` is called or a leaf effect is
//! `.perform(&env)`d.

use std::sync::Arc;

use dialog_query::ConceptQuery;

use dialog_capability::Principal as _;
use dialog_common::ConditionalSend;
use dialog_corpus::Exporter;
use dialog_repository::{Branch, Download, Importer, Revision, Upstream, UpstreamBranch};

use crate::env::{BranchOpenProvider, LoadProvider, SettleProvider};
use crate::error::ReactorError;
use crate::export::Export;
use crate::import::Import;
use crate::moving::{self, Libraries, MoveProvider};
use crate::overlay::OverlayBuilder;
use crate::pull::Pull;
use crate::push::Push;
use crate::query::QueryEffect;
use crate::subscribe::Subscribe;
use crate::transaction::TransactionBuilder;
use crate::trial::{self, Build, Converting};
use crate::{BranchSession, BranchState, Report, RepositoryReference, Step, Waiting};

/// Names a branch within a repository. Acquire the underlying
/// handle with [`Self::acquire`] or chain to a leaf effect.
#[derive(Clone, Copy)]
pub struct BranchReference<'a> {
    /// The parent repository handle.
    pub repository: RepositoryReference<'a>,
    /// Branch name within the repository.
    pub name: &'a str,
}

/// Move what an earlier release stored in `branch` to what this one reads and
/// writes, in one publish: tonk's earlier library withdrawn and the one
/// `libraries` holds put in its place, what a person wrote converted, and
/// their rules moved ([`tonk_migration`]). A branch with an upstream is pulled
/// first. `None` when nothing an earlier release wrote is left.
///
/// For a write into a branch opened outside the reactor (a meta branch a
/// repository route records into, the CLI's account branch), which the gate in
/// [`BranchReference::migrate_once`] does not cover: a commit into what an
/// earlier release wrote is refused, so run this first. Through the reactor,
/// prefer `migrate_once`, which also runs once per process and tells pages
/// that the upgrade is taking place.
pub async fn migrate<Env>(
    branch: &dialog_repository::Branch,
    libraries: &dyn Libraries,
    env: &Env,
) -> Result<Option<Report>, ReactorError>
where
    Env: MoveProvider,
{
    if !moving::is_shut(branch, env).await? {
        // It works without what came late, so nothing of that keeps it shut.
        let moved = moving::relocate(branch, libraries, env).await;
        return Ok(moving::late(branch, moved));
    }
    moving::before::may_leave(branch.name())?;
    moving::may_move(branch, libraries, env).await?;
    // See `migrate_once` for one that was brought back in an earlier layout.
    if !moving::is_earlier(branch, env).await? {
        return moving::relocate(branch, libraries, env).await;
    }
    for round in 1.. {
        if !moving::catch_up(branch, Download::Operational, libraries, env).await? {
            return moving::relocate(branch, libraries, env).await;
        }
        match moving::relocate_and_send(branch, libraries, &|| (), env).await {
            Err(error) if round < moving::ROUNDS && moving::is_overtaken(&error) => {}
            moved => return moved.map_err(|error| moving::unsent(branch, error)),
        }
    }
    unreachable!("the last round returns")
}

/// The move, as the [`Upgrade`] a profile is opened with: before anything
/// writes the profile, and with the profile's library.
///
/// A profile whose branch has an upstream is left as it is. It has to pull
/// first, and pulls as itself, so it opens on what the earlier release wrote
/// and the reactor moves it ([`BranchReference::migrate_once`]).
///
/// [`Upgrade`]: tonk_account::peer::Upgrade
pub struct ProfileUpgrade<'l>(pub &'l dyn Libraries);

impl<S> tonk_account::peer::Upgrade<S> for ProfileUpgrade<'_>
where
    S: dialog_peer::PeerSpace,
    dialog_peer::Peer<S>: MoveProvider,
{
    fn upgrade<'a>(
        &'a self,
        branch: &'a dialog_repository::Branch,
        peer: &'a dialog_peer::Peer<S>,
    ) -> dialog_peer::StepFuture<'a> {
        Box::pin(async move {
            if tonk_account::peer::upstream(branch).is_some() {
                return Ok(());
            }
            // It is on this device alone.
            let unasked = Converting(self.0);
            let libraries: &dyn Libraries = match trial::build() {
                Build::Release => &unasked,
                Build::Trial => self.0,
            };
            let moved = moving::relocate(branch, libraries, peer).await;
            moved
                .map(|_| ())
                .map_err(|error| dialog_peer::PeerError::Upgrade(error.to_string()))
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
            .map_err(|error| ReactorError::unopened(self.repository.name(), name, error))?;
        let stack = branch.stack().perform(env).await;
        let stack = stack.map_err(|error| moving::unreached(&branch, error.into()))?;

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

    /// Move what an earlier release stored to what this one reads and writes,
    /// as [`migrate`] does, once for each time such a head reaches the branch.
    ///
    /// A branch with an upstream is pulled first, without a push, and then
    /// moved under its transactor lock, as a commit is made, so a write that
    /// reaches the branch meanwhile waits for both. Where the upstream isn't
    /// reached, nothing is written and [`ReactorError::Waits`] says so: what
    /// is there can be read, and a commit is refused with the same.
    ///
    /// Every call asks whether the branch is laid out as an earlier release
    /// did, since a pull can bring such a head later: that is read from the
    /// device's own records and the head's root. What came late to a branch of
    /// this release is not asked for, and nobody waits for it: that is
    /// [`convert_late`](Self::convert_late)'s. A second caller during a move waits for it and
    /// then returns `None`, or the same refusal where the move waits for its
    /// server or its person. One that failed runs again at the next commit and
    /// after the next pull that succeeds, and not on a read, which would
    /// repeat an unreachable server for every one. Schedules a poll when it
    /// commits.
    ///
    /// Every commit through the reactor runs this first (see
    /// [`crate::transaction::Commit`]); the worker's query route runs it to
    /// tell the page what is happening.
    pub async fn migrate_once<Env>(&self, env: &Env) -> Result<Option<Report>, ReactorError>
    where
        Env: LoadProvider + BranchOpenProvider + MoveProvider + SettleProvider,
    {
        moving::before::may_leave(self.name)?;
        let session = self.acquire(env).await?;
        let state = &session.state;
        // Said to everyone who asks, not only to the first.
        if state.migration_claimed() && state.waiting() == Some(Waiting::Person) {
            self.may_move(&state.branch, env).await?;
            state.retry_migration();
        }
        // Without the lock first: a branch with nothing to move is the common
        // case, and a read that only asks must not wait for a writer.
        // What says so may be on its server only, and is then waited for.
        let is_shut = async || {
            let shut = moving::is_shut(&state.branch, env).await;
            shut.map_err(|error| moving::unreached(&state.branch, error))
        };
        if state.migration_claimed() || !is_shut().await? {
            return Ok(None);
        }
        let _moving = state.moving().lock().await;
        if state.migration_claimed() {
            // Whoever held the lock tried, and may have begun before the
            // person answered what the move waits for.
            let answered = match state.waiting() {
                Some(Waiting::Person) => {
                    self.may_move(&state.branch, env).await?;
                    true
                }
                Some(Waiting::Paused) => state.sends_paused(),
                _ => false,
            };
            if !answered {
                let waits = state.waiting().map(|waits| waits.error(&state.branch));
                return waits.map_or(Ok(None), Err);
            }
            state.retry_migration();
        }
        if !is_shut().await? {
            return Ok(None);
        }
        state.set_migrating(true);
        // One of this release whose head was brought back in an earlier layout
        // has no server to ask.
        let outcome = match moving::is_earlier(&state.branch, env).await {
            Ok(true) => self.catch_up_and_move(state, env).await,
            Ok(false) => {
                let _transacting = state.transactor().lock().await;
                moving::relocate(&state.branch, self.reactor().libraries(), env).await
            }
            Err(error) => Err(error),
        };
        state.set_migrating(false);
        // What tells how it is to be moved may be on its server only.
        let outcome = outcome.map_err(|error| moving::unreached(&state.branch, error));
        match outcome {
            Ok(report) => {
                state.reopen_migration();
                state.end_move();
                self.reactor().schedule_poll(Arc::clone(state));
                Ok(report)
            }
            Err(error) => {
                // Claimed, so that no read tries it again by itself.
                state.claim_migration();
                state.fail_migration(Waiting::of(&error));
                state.end_move();
                // Who subscribed before the head of an earlier release came,
                // as a page does while its space is joined, reads what this
                // one can't. The stream ends, and the page that opens it
                // again is told what the space waits for.
                if state.waiting().is_some() {
                    state.clear_subscribers();
                }
                Err(error)
            }
        }
    }

    /// Convert what an import of an earlier release's export brought, as
    /// [`convert_late`](Self::convert_late) does, and answer the failure that
    /// one leaves for later.
    ///
    /// # Errors
    ///
    /// What kept it from being converted. That is tried again when the branch
    /// is opened next.
    pub async fn convert<Env>(&self, env: &Env) -> Result<Option<Report>, ReactorError>
    where
        Env: LoadProvider + BranchOpenProvider + MoveProvider,
    {
        let session = self.acquire(env).await?;
        let state = &session.state;
        let _moving = state.moving().lock().await;
        let arrivals = state.arrivals();
        let _transacting = state.transactor().lock().await;
        let report = moving::relocate(&state.branch, self.reactor().libraries(), env).await?;
        state.mark_looked(arrivals);
        self.reactor().schedule_poll(Arc::clone(state));
        Ok(report)
    }

    /// Convert what an earlier release wrote and an import or another device
    /// brought to this branch of this release late, or set it aside with why.
    ///
    /// Asking reads the definitions the branch holds, from its server where
    /// they are not on the device. The branch reads and saves without the
    /// answer, so run this beside what a person waits for, after the branch is
    /// opened and after a pull. It is asked once for each time something came,
    /// and a failure is only logged: it is tried again after the next pull,
    /// and when the branch is opened next. Where this device may not write
    /// there, it is tried again once something comes, or the branch is opened
    /// next: what one who may write converted, say. `None` when there is nothing to
    /// convert, and for a branch that has still to be moved itself
    /// ([`migrate_once`](Self::migrate_once)).
    ///
    /// A branch with an upstream takes it only as the upstream does, as a move:
    /// two devices that each converted it for itself would bring back what a
    /// person takes away on one of them. So it waits while the upstream is out
    /// of reach, refuses, or went on since the last pull, and while the person
    /// has the space paused ([`BranchState::keeps_late`]). No save waits for
    /// that: one that lands meanwhile stands, and the next pull brings the rest.
    ///
    /// # Errors
    ///
    /// [`ReactorError::Paused`] where it waits for the person, who may be told.
    pub async fn convert_late<Env>(&self, env: &Env) -> Result<Option<Report>, ReactorError>
    where
        Env: LoadProvider + BranchOpenProvider + MoveProvider,
    {
        self.look_for_late(false, env).await
    }

    /// [`convert_late`](Self::convert_late) for what was just imported here and
    /// is on no other device: it is converted without the upstream, so that no
    /// other gets it as it was.
    pub async fn convert_imported<Env>(&self, env: &Env) -> Result<Option<Report>, ReactorError>
    where
        Env: LoadProvider + BranchOpenProvider + MoveProvider,
    {
        self.look_for_late(true, env).await
    }

    /// Whether the branch is found to hold what an earlier release wrote and
    /// something brought late, which waits for a push to be converted
    /// ([`convert_late`](Self::convert_late)). It is said once, until a push
    /// has tried. A branch without an upstream has nothing to wait for.
    pub async fn finds_late<Env>(&self, env: &Env) -> Result<bool, ReactorError>
    where
        Env: LoadProvider + BranchOpenProvider + MoveProvider,
    {
        let session = self.acquire(env).await?;
        let state = &session.state;
        let branch = &state.branch;
        // Once for each time something came, as the definitions are read.
        if state.keeps_late()
            || !state.is_unlooked()
            || tonk_account::peer::upstream(branch).is_none()
            || moving::is_shut(branch, env).await?
        {
            return Ok(false);
        }
        let arrivals = state.arrivals();
        if !moving::is_due(branch, env).await? {
            state.mark_looked(arrivals);
            return Ok(false);
        }
        state.keep_late(true);
        Ok(true)
    }

    async fn look_for_late<Env>(
        &self,
        alone: bool,
        env: &Env,
    ) -> Result<Option<Report>, ReactorError>
    where
        Env: LoadProvider + BranchOpenProvider + MoveProvider,
    {
        let session = self.acquire(env).await?;
        let state = &session.state;
        if !state.is_unlooked() {
            return Ok(None);
        }
        let _moving = state.moving().lock().await;
        let arrivals = state.arrivals();
        if !state.is_unlooked() || moving::is_shut(&state.branch, env).await? {
            return Ok(None);
        }
        let found = async {
            // Without the transactor's lock, so that no save waits for it.
            state.keep_late(false);
            if !moving::is_due(&state.branch, env).await? {
                return Ok(None);
            }
            let libraries = self.reactor().libraries();
            if !alone && tonk_account::peer::upstream(&state.branch).is_some() {
                state.keep_late(true);
                let person = self.reactor().profile().did();
                if moving::is_paused(&state.branch, &person, env).await? {
                    return Err(ReactorError::Paused);
                }
                // Nor here, where a save would wait for the server.
                let sent = moving::relocate_and_send(&state.branch, libraries, &|| (), env);
                match sent.await {
                    Err(error) if moving::serves_nothing_yet(&error) => {}
                    sent => return sent,
                }
            }
            let _transacting = state.transactor().lock().await;
            moving::relocate(&state.branch, libraries, env).await
        };
        let found = found.await;
        if found.is_ok() {
            state.keep_late(false);
        }
        // One who may only read is refused by every pull's end as well, each
        // time after the whole conversion. So it is asked when something comes.
        if let Err(error) = &found
            && crate::refusal::authorization_reason(error).is_none()
        {
            state.fail_look();
        }
        state.mark_looked(arrivals);
        if matches!(found, Err(ReactorError::Paused)) {
            return Err(ReactorError::Paused);
        }
        let found = moving::late(&state.branch, found);
        if found.is_some() {
            self.reactor().schedule_poll(Arc::clone(state));
        }
        Ok(found)
    }

    /// Refuse to sync the branch while it waits for its person: it was not
    /// moved, and they have not asked for it.
    ///
    /// Where two such heads have to be merged, the merge is in this release's
    /// format, which the earlier one refuses. Pushed, it would shut out every
    /// device still on that release, though nobody asked for the move. Every
    /// pull and push through the reactor asks this first; who syncs the branch
    /// by its handle asks it itself.
    ///
    /// A branch of this release that a device brought back in an earlier layout
    /// is moved here, since Dialog pushes none that waits for that. A handle
    /// that was opened before has to be refreshed after.
    ///
    /// # Errors
    ///
    /// [`ReactorError::Held`], with how to ask for the move.
    pub async fn may_sync<Env>(&self, env: &Env) -> Result<(), ReactorError>
    where
        Env: LoadProvider + BranchOpenProvider + MoveProvider,
    {
        let session = self.acquire(env).await?;
        let branch = &session.state.branch;
        // That is asked of local records alone.
        if !branch.needs_migration(env).await? {
            return Ok(());
        }
        self.may_move(branch, env).await?;
        if moving::is_earlier(branch, env).await? {
            return Ok(());
        }
        let _moving = session.state.moving().lock().await;
        let _transacting = session.state.transactor().lock().await;
        if moving::relocate(branch, self.reactor().libraries(), env)
            .await?
            .is_some()
        {
            session.state.reopen_migration();
            self.reactor().schedule_poll(Arc::clone(&session.state));
        }
        Ok(())
    }

    /// Whether the branch has to be moved and its server asked first, as
    /// [`migrate_once`](Self::migrate_once) does. A worker that starts asks
    /// this, so that it doesn't wait for a server.
    pub async fn moves_with_server<Env>(&self, env: &Env) -> Result<bool, ReactorError>
    where
        Env: LoadProvider + BranchOpenProvider + MoveProvider,
    {
        let session = self.acquire(env).await?;
        let state = &session.state;
        Ok(tonk_account::peer::upstream(&state.branch).is_some()
            && moving::is_earlier(&state.branch, env).await?)
    }

    async fn catch_up_and_move<Env>(
        &self,
        state: &Arc<BranchState>,
        env: &Env,
    ) -> Result<Option<Report>, ReactorError>
    where
        Env: LoadProvider + BranchOpenProvider + MoveProvider + SettleProvider,
    {
        let branch = &state.branch;
        let libraries = self.reactor().libraries();
        let joining = Converting(libraries);
        let libraries: &dyn Libraries = match self.may_move(branch, env).await {
            Ok(()) => &joining,
            // Another device moved it for everyone, this person included.
            Err(ReactorError::Held { .. })
                if libraries.goes_along() && moving::is_moved_there(branch, env).await =>
            {
                &joining
            }
            Err(error) => return Err(error),
        };
        let shared = tonk_account::peer::upstream(branch).is_some();
        let asks = shared && libraries.asks_before_sending() && !state.sends_paused();
        if asks && moving::is_paused(branch, &self.reactor().profile().did(), env).await? {
            return Err(ReactorError::Paused);
        }
        for round in 1.. {
            let mut served = shared;
            if shared {
                state.come_to(Step::Fetching);
                let pulled = async {
                    let mut pull = self.pull(Download::QueriedRanges).of_the_move();
                    if moving::ask_upstream(branch, env).await? {
                        pull = pull.assuming_upstream();
                    }
                    moving::before::keep(branch, false, libraries, env).await?;
                    pull.perform(env).await
                };
                match pulled.await {
                    Ok(_) => state.miss_aside(None),
                    Err(error) if moving::serves_nothing_yet(&error) => served = false,
                    // Something else that has the branch open moved its head,
                    // as signing in does. No server is waited for.
                    Err(error) if round < moving::ROUNDS && moving::is_moved_here(&error) => {
                        branch.refresh(env).await.map_err(|error| {
                            ReactorError::unopened(branch.of().as_ref(), branch.name(), error)
                        })?;
                        continue;
                    }
                    Err(error) => return Err(moving::waits(branch, error)),
                }
            }
            let _transacting = state.transactor().lock().await;
            state.come_to(Step::Converting);
            if !served {
                return moving::relocate(branch, libraries, env).await;
            }
            // The state itself is of one thread in the browser.
            let steps = state.step();
            let sending = || {
                steps.send_replace(Some(Step::Sending));
            };
            match moving::relocate_and_send(branch, libraries, &sending, env).await {
                Err(error) if round < moving::ROUNDS && moving::is_overtaken(&error) => {}
                moved => return moved.map_err(|error| moving::unsent(branch, error)),
            }
        }
        unreachable!("the last round returns")
    }

    /// Refuse to move `branch`, which is this one, where that is for its person
    /// to ask ([`crate::trial`]). Once released, tonk moves a profile that is
    /// signed in to no account unasked: it is on this device alone, and tonk
    /// does not start without it.
    async fn may_move<Env>(&self, branch: &Branch, env: &Env) -> Result<(), ReactorError>
    where
        Env: MoveProvider,
    {
        let is_here_alone =
            self.repository.is_profile() && tonk_account::peer::upstream(branch).is_none();
        if is_here_alone && trial::build() == Build::Release {
            return Ok(());
        }
        moving::may_move(branch, self.reactor().libraries(), env).await
    }

    /// Refuse a write to a branch that is there to be read only
    /// ([`read_aside`](Self::read_aside)). Every commit through the reactor
    /// asks this; who commits to the branch by its handle asks it itself.
    ///
    /// # Errors
    ///
    /// [`ReactorError::ReadOnly`], and [`ReactorError::Kept`].
    pub fn may_write(&self) -> Result<(), ReactorError> {
        moving::before::may_leave(self.name)?;
        match moving::is_aside(self.name) {
            true => Err(ReactorError::ReadOnly),
            false => Ok(()),
        }
    }

    /// The branch to read what is here from, while this one waits for its
    /// server, for access to it, or for its person to let it send: `None`
    /// where it waits for none of these.
    ///
    /// It is made of what this device holds, and moved by itself. It has no
    /// upstream and takes no commit, and this branch stays as it was: what it
    /// has not sent is moved and sent with it once it can be.
    ///
    /// What others wrote since is brought to it from the same upstream, and
    /// only that is converted, so one branch serves until this one is moved.
    /// This one takes up none of it: with what this device has not sent, that
    /// would be a merge, which an earlier release can't open.
    ///
    /// What this device never read is fetched first where the server gives it.
    /// Where it doesn't, the move needs only the parts of the tree it writes
    /// to, so a device that holds a part is shown that part, unless one of
    /// those is what is away. A tree laid out before dialog 0.3 is written
    /// anew and has to be here whole.
    ///
    /// # Errors
    ///
    /// Why it was not made. It is not tried again for the same head before
    /// the server has answered a pull.
    pub async fn read_aside<Env>(&self, env: &Env) -> Result<Option<String>, ReactorError>
    where
        Env: LoadProvider + BranchOpenProvider + MoveProvider,
    {
        let session = self.acquire(env).await?;
        let state = &session.state;
        // One that is being sent holds the other lock until it is, and leaves
        // the branch as it was until then.
        let _moving = match state.waiting() {
            Some(Waiting::Sending) => None,
            _ => Some(state.moving().lock().await),
        };
        let _making = state.aside().lock().await;
        let fetches = match state.waiting() {
            Some(Waiting::Proof | Waiting::Paused | Waiting::Person) => true,
            Some(Waiting::Server | Waiting::Sending) => false,
            _ => return Ok(None),
        };
        let Some(head) = state.branch.revision() else {
            return Ok(None);
        };
        if let Some((missed, reason)) = state.missed_aside()
            && missed == head
        {
            return Err(ReactorError::Upgrade { reason });
        }
        let made = self.make_aside(state, &head, fetches, env).await;
        if let Ok(name) = &made {
            self.acquire_aside(name, env).await?;
        }
        match &made {
            // Of what the server was last known to hold: it is not asked.
            Ok(name) if fetches => self.try_bring(state, name, env).await,
            Ok(_) => {}
            Err(error) => state.miss_aside(Some((head, error.to_string()))),
        }
        made.map(Some)
    }

    /// Bring what others wrote to the branch this one is read from while it
    /// waits ([`read_aside`](Self::read_aside)), if there is one. Unless
    /// `confirm`, its server is not asked where it stands.
    pub(crate) async fn follow_aside<Env>(&self, confirm: bool, env: &Env)
    where
        Env: LoadProvider + BranchOpenProvider + MoveProvider,
    {
        let follows = async {
            let session = self.acquire(env).await?;
            let state = &session.state;
            let _making = state.aside().lock().await;
            let Some(head) = state.branch.revision() else {
                return Ok(());
            };
            let name = moving::aside(&head);
            let aside = self.acquire_aside(&name, env).await?;
            let aside = &aside.state.branch;
            if aside.revision().is_none() || moving::is_shut(aside, env).await? {
                return Ok(());
            }
            if confirm && !moving::ask_upstream(&state.branch, env).await? {
                return Ok(());
            }
            self.try_bring(state, &name, env).await;
            Ok::<_, ReactorError>(())
        };
        if let Err(error) = follows.await {
            dialog_common::log!("'{}' is read as it was: {error}", self.name);
        }
    }

    /// The branch `name`, which this one is read from, as it stands in the
    /// store: it is made by another handle, and may have been held open here
    /// before, without a head.
    async fn acquire_aside<Env>(&self, name: &str, env: &Env) -> Result<BranchSession, ReactorError>
    where
        Env: LoadProvider + BranchOpenProvider + MoveProvider,
    {
        let session = self.repository.branch(name).acquire(env).await?;
        let refreshed = session.state.branch.refresh(env).await;
        refreshed.map_err(|error| ReactorError::unopened(self.repository.name(), name, error))?;
        Ok(session)
    }

    /// [`bring`](Self::bring), or say why not: what is there stays readable.
    async fn try_bring<Env>(&self, state: &BranchState, name: &str, env: &Env)
    where
        Env: LoadProvider + BranchOpenProvider + MoveProvider,
    {
        if let Err(error) = self.bring(state, name, env).await {
            dialog_common::log!("'{}' is read as it was: {error}", self.name);
        }
    }

    /// Merge the last known head of this branch's upstream into the branch
    /// `name`, which this one is read from, and convert what is new.
    async fn bring<Env>(
        &self,
        state: &BranchState,
        name: &str,
        env: &Env,
    ) -> Result<(), ReactorError>
    where
        Env: LoadProvider + BranchOpenProvider + MoveProvider,
    {
        let session = self.acquire_aside(name, env).await?;
        let aside = &session.state.branch;
        let source = match tonk_account::peer::upstream(&state.branch) {
            Some(Upstream::Local { branch, .. }) => {
                let repository = self.repository.acquire(env).await?;
                let open = repository.repository().branch(branch).open();
                UpstreamBranch::from(open.perform(env).await.map_err(moving::failed)?)
            }
            Some(Upstream::Remote { remote, branch, .. }) => {
                let open = remote.branch(branch).open();
                UpstreamBranch::from(open.perform(env).await.map_err(moving::failed)?)
            }
            Some(Upstream::Unreachable { .. }) | None => return Ok(()),
        };
        // Until what came is converted the branch can't be read: who reads it
        // waits for this lock.
        let _moving = session.state.moving().lock().await;
        let _transacting = session.state.transactor().lock().await;
        let pull = aside.pull(Download::Everything).from(source);
        if pull.assuming_upstream().perform(env).await?.is_none() {
            return Ok(());
        }
        let libraries = Converting(self.reactor().libraries());
        let converted = moving::relocate(aside, &libraries, env).await;
        self.reactor().schedule_poll(Arc::clone(&session.state));
        converted.map(|_| ())
    }

    /// Fetch whole what this device holds in part of a branch that has still
    /// to be moved, so that it can be shown ([`read_aside`](Self::read_aside))
    /// where it is opened first with no server in reach. Whether there was
    /// such a branch here.
    ///
    /// Nothing is moved and the branch isn't held open: what is open is pulled
    /// by the background sync, and a pull may move it. One that its person
    /// paused is left alone, as is one with no server and one that has no head.
    ///
    /// # Errors
    ///
    /// What kept it from being fetched. What came until then stays.
    pub async fn fetch_unmoved<Env>(&self, env: &Env) -> Result<bool, ReactorError>
    where
        Env: LoadProvider + BranchOpenProvider + MoveProvider,
    {
        let repository = self.repository.load(env).await?;
        let open = repository.branch(self.name).open().perform(env).await;
        let branch =
            open.map_err(|error| ReactorError::unopened(self.repository.name(), self.name, error))?;
        if branch.revision().is_none()
            || tonk_account::peer::upstream(&branch).is_none()
            || !moving::is_earlier(&branch, env).await?
            || moving::is_paused(&branch, &self.reactor().profile().did(), env).await?
        {
            return Ok(false);
        }
        branch
            .download(Download::Everything)
            .perform(env)
            .await
            .map_err(moving::failed)?;
        Ok(true)
    }

    async fn make_aside<Env>(
        &self,
        state: &BranchState,
        head: &Revision,
        fetches: bool,
        env: &Env,
    ) -> Result<String, ReactorError>
    where
        Env: LoadProvider + BranchOpenProvider + MoveProvider,
    {
        let name = moving::aside(head);
        let repository = self.repository.acquire(env).await?;
        let open = repository.repository().branch(name.as_str()).open();
        let aside = open
            .perform(env)
            .await
            .map_err(|error| ReactorError::unopened(self.repository.name(), &name, error))?;
        if aside.revision().is_some() && !moving::is_shut(&aside, env).await? {
            return Ok(name);
        }
        if fetches
            && let Err(error) = state
                .branch
                .download(Download::Everything)
                .perform(env)
                .await
        {
            dialog_common::log!(
                "'{}' is shown from what is here: {error}",
                state.branch.name()
            );
        }
        // One that was stopped before all it holds was converted is converted
        // from where it stands.
        if aside.revision().is_none() {
            aside
                .reset(head.clone())
                .perform(env)
                .await
                .map_err(moving::failed)?;
        }
        // It is on this device alone, so nobody is asked for it.
        let libraries = Converting(self.reactor().libraries());
        moving::relocate(&aside, &libraries, env).await?;
        Ok(name)
    }

    /// Whether [`migrate_once`](Self::migrate_once) would move anything, or is
    /// moving it now, and has not failed to since the branch was opened. One
    /// that waits for its server or its person
    /// ([`BranchState::waiting`]) has not failed: whoever opens the branch
    /// after the first is told of it as well. A page reads this to show that
    /// an upgrade is taking place before it waits for its rows.
    pub async fn migration_pending<Env>(&self, env: &Env) -> Result<bool, ReactorError>
    where
        Env: LoadProvider + BranchOpenProvider + MoveProvider,
    {
        let session = self.acquire(env).await?;
        if session.state.is_migrating() {
            return Ok(true);
        }
        if session.state.migration_claimed() {
            return Ok(session.state.waiting().is_some());
        }
        moving::is_shut(&session.state.branch, env).await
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
    use crate::trial::Converting;
    use dialog_capability::Principal as _;
    use dialog_corpus::{Cardinality, Entity, Relation, Statement, Update, Value};
    use dialog_effects::storage::{Directory, Location};
    use dialog_peer::{Peer, PeerError, StepFuture};
    use dialog_repository::{Branch, Repository};
    use dialog_storage::provider::storage::{NativeSpace, Storage};
    use std::sync::atomic::{AtomicBool, Ordering};
    use tonk_account::peer::{Upgrade, open_peer, open_system};
    use tonk_library::Bundled;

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
        let peer = open(directory, &ProfileUpgrade(&Converting(Bundled))).await?;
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
        assert!(!tonk_migration::needed(peer.state(), peer).await?);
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
                    return ProfileUpgrade(&Converting(Bundled))
                        .upgrade(branch, peer)
                        .await;
                }
                let other = Repository::from(peer.did())
                    .branch(branch.name())
                    .open()
                    .perform(peer)
                    .await
                    .map_err(|error| PeerError::Upgrade(error.to_string()))?;
                ProfileUpgrade(&Converting(Bundled))
                    .upgrade(&other, peer)
                    .await?;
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

        assert_moved(&open(&directory, &ProfileUpgrade(&Converting(Bundled))).await?).await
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
        assert!(tonk_migration::needed(peer.state(), &peer).await?);
        drop(peer);

        assert_moved(&open(&directory, &ProfileUpgrade(&Converting(Bundled))).await?).await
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
        let reactor = crate::Reactor::new(peer.credential().clone())
            .with_libraries(std::sync::Arc::new(Converting(Bundled)));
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
            // The block that is missing, and not that a move is due. Which of
            // the move's reads meets it first, and so names it, is up to the
            // shape of the tree.
            assert!(
                matches!(
                    error,
                    crate::ReactorError::Commit(dialog_repository::CommitError::Fact(_))
                        | crate::ReactorError::Upgrade { .. }
                ),
                "{error:?}"
            );
            let says = error.to_string();
            assert!(says.contains("Block not found in storage"), "{says}");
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

        assert_moved(&open(&directory, &ProfileUpgrade(&Converting(Bundled))).await?).await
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
        let reactor = crate::Reactor::new(peer.credential().clone())
            .with_libraries(std::sync::Arc::new(Converting(Bundled)));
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
