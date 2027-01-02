//! [`BranchState`] — cached branch handle, the stack over it, and the
//! connections streaming its subscriptions. Lives behind an `Arc`;
//! subscription operations on the branch happen directly on the state
//! without routing through the reactor's name-keyed lookup.

use std::sync::Arc;

use bytes::Bytes;
use dialog_corpus::{Entity, Statement};
use dialog_query::ConceptQuery;
use dialog_repository::{
    Branch, CommitError, Ephemeral, PreparedPull, Revision, Stack, session_layer,
};
use parking_lot::Mutex;
use tokio::sync::mpsc;

use crate::ReactorError;
use crate::env::SettleProvider;
use crate::refusal::Newer;
use crate::subscription::{Connection, Listener, Plan, QueryHash, Subscriber};

/// What a move that was not made waits for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Waiting {
    /// Its server, which was not reached.
    Server,
    /// Its server, which is being sent the move and takes long
    /// ([`BranchState::sends_slowly`]).
    Sending,
    /// A proof that this device may read the space.
    Proof,
    /// Its person, who paused it and is asked whether it may send once.
    Paused,
    /// Its person, who has to ask for it ([`crate::trial`]).
    Person,
    /// Somebody who may change the space, and asks for it: this one's person
    /// may only read it.
    Writer,
    /// An update of tonk: a later release moved what its server holds.
    Update(Newer),
}

impl Waiting {
    /// What a move that failed with `error` waits for, if it is to be tried
    /// again.
    pub fn of(error: &ReactorError) -> Option<Self> {
        match error {
            ReactorError::Waits { refused: true, .. } => Some(Self::Proof),
            ReactorError::Waits { .. } => Some(Self::Server),
            ReactorError::Sending => Some(Self::Sending),
            ReactorError::Paused => Some(Self::Paused),
            ReactorError::Held { .. } => Some(Self::Person),
            ReactorError::NewerFormat { source, .. } => Newer::of(source).map(Self::Update),
            _ => None,
        }
    }

    /// Whether it may come by itself, so that trying again has a point.
    pub fn passes(self) -> bool {
        matches!(self, Self::Server | Self::Sending | Self::Proof)
    }

    /// The error for whoever asks after a move of `branch` that failed waiting
    /// for this.
    pub(crate) fn error(self, branch: &Branch) -> ReactorError {
        let refused = match self {
            Self::Update(newer) => return newer.error(branch),
            Self::Person | Self::Writer => {
                let reason = crate::trial::refusal(crate::trial::ASKING);
                return ReactorError::Held { reason };
            }
            Self::Paused => return ReactorError::Paused,
            Self::Sending => return ReactorError::Sending,
            Self::Proof => true,
            Self::Server => false,
        };
        let reason = "it was tried a moment ago".to_owned();
        ReactorError::Waits { reason, refused }
    }
}

/// How far a move has come, in the order of its steps.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// What its server holds is fetched, with what others changed.
    Fetching,
    /// All of it is converted on this device.
    Converting,
    /// It is sent, for everyone who shares it. The branch has it after that.
    Sending,
}

/// A branch's head joined with its upstream's, which the branch has not taken
/// up.
struct Joined {
    head: Revision,
    upstream: Option<Revision>,
    revision: Option<Revision>,
}

/// Cached branch handle plus the subscriptions registered
/// against it. Held inside the reactor's cache as
/// `Arc<BranchState>` so callers can hand the state around
/// without re-locking the reactor's outer map.
pub struct BranchState {
    /// The open dialog branch handle. Cheap to clone (internal
    /// `Cell<Revision>` keeps this handle current as the branch
    /// advances).
    pub branch: Branch,
    /// The [`Stack`] every commit on this branch goes through: the
    /// branch as primary with the layers its schema declares, and the
    /// `channel:` loopback a committed command lands in for one tick.
    /// Opened with the branch ([`acquire`]) and shared by every writer
    /// after; see [`Self::stack`].
    ///
    /// [`acquire`]: crate::BranchReference::acquire
    stack: Stack,
    /// Whether the embedder has registered its providers on the stack
    /// ([`provide_once`](Self::provide_once)).
    provided: std::sync::atomic::AtomicBool,
    /// The connections streaming this branch's subscriptions, in the
    /// order they were made. The evaluations are the stack's
    /// ([`Stack::subscribe`]); [`Self::deliver`] sends each connection
    /// what the stack delivered it, lowest level first.
    listeners: Mutex<Vec<Listener>>,
    /// Serializes *transactions* on this branch — concurrent writers (e.g.
    /// two browser tabs committing through one service worker) line up rather
    /// than racing the head CAS and failing. Guards nothing but the right to be
    /// the one committing; the commit's data lives on the branch handle.
    ///
    /// An async [`tokio::sync::Mutex`], not `parking_lot`, because the guard is
    /// held *across* the commit's `await`s. A mutex, not an `RwLock`: only
    /// writers take it (readers and sync don't), so there is no read side to
    /// share. Deliberately separate from the reactor's `TonkState` lock and NOT
    /// taken by sync: sync coordinates with transactions through the head CAS
    /// (it refreshes and retries on a mismatch), so it must never wait on — or
    /// block — a transaction. Per branch, so commits to different branches
    /// proceed in parallel.
    transactor: tokio::sync::Mutex<()>,
    /// Held by whoever moves this branch from an earlier release, across the
    /// pull that comes first and the move, so that another caller waits for
    /// both and then finds them done.
    moving: tokio::sync::Mutex<()>,
    /// Held by whoever makes the branch to read from.
    aside: tokio::sync::Mutex<()>,
    /// See [`Self::trying`].
    trying: tokio::sync::Mutex<()>,
    /// See [`Self::hurry`].
    hurry: tokio::sync::Notify,
    /// See [`Self::refused`].
    refused: tokio::sync::Notify,
    /// See [`Self::move_ended`].
    ended: tokio::sync::Notify,
    /// Counts each delivery, which every settle ends with. What keeps
    /// something of the branch beside its subscriptions waits on it
    /// ([`Self::delivered`]).
    delivered: tokio::sync::watch::Sender<u64>,
    /// Whether [`BranchReference::migrate_once`] has run this branch's one
    /// migration since it was opened (to completion or to a failure). A
    /// call that found nothing to move does not set it.
    ///
    /// [`BranchReference::migrate_once`]: crate::BranchReference::migrate_once
    migration_claimed: std::sync::atomic::AtomicBool,
    /// Whether that migration ended in a failure, so that it is run again
    /// when there is reason to think it can finish
    /// ([`Self::retry_migration`]).
    migration_failed: std::sync::atomic::AtomicBool,
    /// What the move waited for the last time it was tried.
    waiting: Mutex<Option<Waiting>>,
    /// Whether a person let it send its move though they paused it.
    sends_paused: std::sync::atomic::AtomicBool,
    /// The head no branch to read from could be made of, and why
    /// ([`BranchReference::read_aside`]).
    ///
    /// [`BranchReference::read_aside`]: crate::BranchReference::read_aside
    missed_aside: Mutex<Option<(Revision, String)>>,
    /// What is here joined with what others wrote, for a branch to read from
    /// while this one waits.
    joined: Mutex<Option<Joined>>,
    /// How often something was brought to this branch, by which what an
    /// earlier release wrote can have come late.
    arrivals: std::sync::atomic::AtomicU64,
    /// At which of those [`BranchReference::convert_late`] has looked: asking
    /// reads every rule and definition, so it is asked once for each.
    ///
    /// [`BranchReference::convert_late`]: crate::BranchReference::convert_late
    looked: std::sync::atomic::AtomicU64,
    /// Whether the last look failed.
    look_failed: std::sync::atomic::AtomicBool,
    /// Whether what came late waits to be converted with a push.
    keeps_late: std::sync::atomic::AtomicBool,
    /// Whether that migration is running now: claimed, found needed, and
    /// not yet finished. A page asking whether to show an upgrade notice
    /// reads it.
    migrating: std::sync::atomic::AtomicBool,
    /// How far that migration has come ([`Self::steps`]).
    step: tokio::sync::watch::Sender<Option<Step>>,
    /// How many [`DeliveryHold`]s are alive. While any is, [`Self::deliver`]
    /// sends nothing: evaluations go on and queue in each connection's
    /// reader, and the last hold to drop delivers them as one net change.
    holds: std::sync::atomic::AtomicUsize,
}

/// Keeps a branch's connections from being sent frames while it lives
/// ([`BranchState::hold_delivery`]). For a branch passing through states
/// no reader should see, such as one whose content is withdrawn ahead of a
/// pull that brings it back: dropping the hold delivers what queued
/// meanwhile, and rows withdrawn and restored in that time cancel out.
#[must_use = "delivery resumes as soon as the hold is dropped"]
pub struct DeliveryHold(Arc<BranchState>);

impl Drop for DeliveryHold {
    fn drop(&mut self) {
        use std::sync::atomic::Ordering;
        if self.0.holds.fetch_sub(1, Ordering::AcqRel) == 1 {
            self.0.deliver();
        }
    }
}

impl BranchState {
    /// Construct a fresh state over an open branch and the stack opened
    /// over it.
    pub fn new(branch: Branch, stack: Stack) -> Self {
        Self {
            branch,
            stack,
            provided: std::sync::atomic::AtomicBool::new(false),
            listeners: Mutex::new(Vec::new()),
            transactor: tokio::sync::Mutex::new(()),
            moving: tokio::sync::Mutex::new(()),
            aside: tokio::sync::Mutex::new(()),
            trying: tokio::sync::Mutex::new(()),
            hurry: tokio::sync::Notify::new(),
            refused: tokio::sync::Notify::new(),
            ended: tokio::sync::Notify::new(),
            delivered: tokio::sync::watch::channel(0).0,
            migration_claimed: std::sync::atomic::AtomicBool::new(false),
            migration_failed: std::sync::atomic::AtomicBool::new(false),
            waiting: Mutex::new(None),
            sends_paused: std::sync::atomic::AtomicBool::new(false),
            missed_aside: Mutex::new(None),
            joined: Mutex::new(None),
            arrivals: std::sync::atomic::AtomicU64::new(1),
            looked: std::sync::atomic::AtomicU64::new(0),
            keeps_late: std::sync::atomic::AtomicBool::new(false),
            look_failed: std::sync::atomic::AtomicBool::new(false),
            migrating: std::sync::atomic::AtomicBool::new(false),
            step: tokio::sync::watch::channel(None).0,
            holds: std::sync::atomic::AtomicUsize::new(0),
        }
    }

    /// Hold every connection's frames until the returned hold, and any
    /// other alive, drops. See [`DeliveryHold`].
    pub fn hold_delivery(self: &Arc<Self>) -> DeliveryHold {
        self.holds.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        DeliveryHold(Arc::clone(self))
    }

    /// The lock of the branch's move. Take it before the transactor's.
    pub(crate) fn moving(&self) -> &tokio::sync::Mutex<()> {
        &self.moving
    }

    /// The lock of whoever makes the branch to read from.
    pub(crate) fn aside(&self) -> &tokio::sync::Mutex<()> {
        &self.aside
    }

    /// Mark the one migration this branch runs while open as run.
    pub(crate) fn claim_migration(&self) {
        self.migration_claimed
            .store(true, std::sync::atomic::Ordering::Release);
    }

    /// Mark that migration as failed, and what the branch `waits` for.
    pub(crate) fn fail_migration(&self, waits: Option<Waiting>) {
        *self.waiting.lock() = waits;
        self.migration_failed
            .store(true, std::sync::atomic::Ordering::Release);
        self.refused.notify_waiters();
    }

    /// Have the branch wait for its person though nothing in it has to be
    /// moved: what its server holds has to be, and whether that is taken in is
    /// for them to say.
    pub fn ask_person(&self) {
        self.claim_migration();
        self.fail_migration(Some(Waiting::Person));
    }

    /// Say that the move which is running takes long: whoever waits for it is
    /// told ([`refused`](Self::refused)), and shown what is here meanwhile. It
    /// goes on, and what it comes to replaces this. Whether one is running.
    pub fn sends_slowly(&self) -> bool {
        if !self.is_migrating() {
            return false;
        }
        *self.waiting.lock() = Some(Waiting::Sending);
        self.refused.notify_waiters();
        true
    }

    /// Let a migration that failed run again. Called where a cause may be
    /// gone or somebody waits for the answer: a pull that succeeded, a
    /// commit. A read does not call it, so a cause that stays is not met
    /// on every read.
    pub fn retry_migration(&self) {
        if self
            .migration_failed
            .swap(false, std::sync::atomic::Ordering::AcqRel)
        {
            self.migration_claimed
                .store(false, std::sync::atomic::Ordering::Release);
        }
    }

    /// Have the next try move the branch and send that, though its person
    /// paused it ([`ReactorError::Paused`](crate::ReactorError::Paused)): they
    /// said so. It stays paused.
    pub fn send_paused(&self) {
        self.sends_paused
            .store(true, std::sync::atomic::Ordering::Release);
        self.retry_migration();
        self.hurry();
    }

    /// Whether the branch is to send its move though it is paused.
    pub(crate) fn sends_paused(&self) -> bool {
        self.sends_paused.load(std::sync::atomic::Ordering::Acquire)
    }

    /// The head no branch to read from could be made of, and why.
    pub(crate) fn missed_aside(&self) -> Option<(Revision, String)> {
        self.missed_aside.lock().clone()
    }

    /// Keep that no branch to read from could be made, or that it may be tried
    /// again.
    pub(crate) fn miss_aside(&self, missed: Option<(Revision, String)>) {
        *self.missed_aside.lock() = missed;
    }

    /// The upstream's head and `head` joined with it, as last found: the inner
    /// `None` where there is nothing to join, or no branch to read from could
    /// be made of it, and the outer where nobody has looked for this `head`.
    pub(crate) fn joined(&self, head: &Revision) -> Option<Option<(Revision, Revision)>> {
        let joined = self.joined.lock();
        let joined = joined.as_ref().filter(|joined| joined.head == *head)?;
        Some(joined.upstream.clone().zip(joined.revision.clone()))
    }

    /// Keep what `prepared` joins `head` with. The same two joined again are
    /// what they were, so the first is kept, as is that it could not be shown.
    pub(crate) fn join(&self, head: &Revision, prepared: &PreparedPull<'_>) {
        let upstream = prepared.upstream().cloned();
        let mut joined = self.joined.lock();
        let is_kept = joined
            .as_ref()
            .is_some_and(|joined| joined.head == *head && joined.upstream == upstream);
        if !is_kept {
            *joined = Some(Joined {
                head: head.clone(),
                upstream,
                revision: prepared.revision().cloned(),
            });
        }
    }

    /// Keep that what was joined with `head` can't be shown.
    pub(crate) fn miss_joined(&self, head: &Revision) {
        if let Some(joined) = self.joined.lock().as_mut()
            && joined.head == *head
        {
            joined.revision = None;
        }
    }

    /// What the move waited for the last time it was tried, until it is made.
    pub fn waiting(&self) -> Option<Waiting> {
        *self.waiting.lock()
    }

    /// Held by the one of those waiting for a move who tries it again, across
    /// its tries and the time between them.
    pub async fn trying(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.trying.lock().await
    }

    /// The next failure of the move, from this call on. Ask for it before
    /// [`waiting`](Self::waiting), so that none falls between the two.
    pub fn refused(&self) -> impl Future<Output = ()> + '_ {
        self.refused.notified()
    }

    /// The end of the move which is running, from this call on, whatever came
    /// of it. Ask for it before [`is_migrating`](Self::is_migrating), so that
    /// it does not fall between the two.
    pub fn move_ended(&self) -> impl Future<Output = ()> + '_ {
        self.ended.notified()
    }

    /// The step the move which is running has come to, and each one it goes on
    /// to. `None` while none runs.
    pub fn steps(&self) -> tokio::sync::watch::Receiver<Option<Step>> {
        self.step.subscribe()
    }

    /// What says how far the move has come.
    pub(crate) fn step(&self) -> &tokio::sync::watch::Sender<Option<Step>> {
        &self.step
    }

    /// Say that the move has come to `step`.
    pub fn come_to(&self, step: Step) {
        self.step.send_replace(Some(step));
    }

    /// Wake who waits for that.
    pub fn end_move(&self) {
        self.step.send_replace(None);
        self.ended.notify_waiters();
    }

    /// Have whoever waits between two tries of the move try now.
    pub fn hurry(&self) {
        self.hurry.notify_waiters();
    }

    /// Wait until [`hurry`](Self::hurry) is called.
    pub async fn hurried(&self) {
        self.hurry.notified().await;
    }

    /// How often something was brought to the branch.
    pub(crate) fn arrivals(&self) -> u64 {
        self.arrivals.load(std::sync::atomic::Ordering::Acquire)
    }

    /// Keep that everything up to `arrivals` was looked at for what came late
    /// from an earlier release. What was brought meanwhile was not.
    pub(crate) fn mark_looked(&self, arrivals: u64) {
        self.looked
            .fetch_max(arrivals, std::sync::atomic::Ordering::AcqRel);
    }

    /// Whether anything was brought to the branch that nobody has looked at
    /// for what came late from an earlier release.
    pub(crate) fn is_unlooked(&self) -> bool {
        self.looked.load(std::sync::atomic::Ordering::Acquire) < self.arrivals()
    }

    /// Look again for what came late, or for what has waited since. Whoever
    /// brings something to the branch by its handle, and not through the
    /// reactor, says so with this, and whoever is let in to it anew.
    pub fn look_again(&self) {
        self.arrivals
            .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
    }

    /// A push was `taken`, so this device may write there. What came late and
    /// was refused before is looked at again.
    pub(crate) fn sent(&self, taken: bool) {
        if taken && self.keeps_late() {
            self.look_again();
        }
    }

    /// Mark the last look as failed.
    pub(crate) fn fail_look(&self) {
        self.look_failed
            .store(true, std::sync::atomic::Ordering::Release);
    }

    /// Whether the branch holds what an earlier release wrote and something
    /// brought late, which waits until it can be sent converted: its upstream
    /// is out of reach, or its person paused it.
    pub fn keeps_late(&self) -> bool {
        self.keeps_late.load(std::sync::atomic::Ordering::Acquire)
    }

    pub(crate) fn keep_late(&self, keeps: bool) {
        self.keeps_late
            .store(keeps, std::sync::atomic::Ordering::Release);
    }

    /// Look again where the last look failed: a pull succeeded, so a server
    /// that was out of reach may be there now.
    pub(crate) fn retry_look(&self) {
        if self
            .look_failed
            .swap(false, std::sync::atomic::Ordering::AcqRel)
        {
            self.look_again();
        }
    }

    /// Ask again: a pull or an import may have brought what an earlier release wrote.
    pub(crate) fn reopen_migration(&self) {
        *self.waiting.lock() = None;
        self.look_again();
        self.migration_claimed
            .store(false, std::sync::atomic::Ordering::Release);
    }

    /// Whether the migration has run, to completion or to a failure.
    pub(crate) fn migration_claimed(&self) -> bool {
        self.migration_claimed
            .load(std::sync::atomic::Ordering::Acquire)
    }

    /// Mark the migration as running, or as finished.
    pub(crate) fn set_migrating(&self, running: bool) {
        self.migrating
            .store(running, std::sync::atomic::Ordering::Release);
    }

    /// Whether the migration is running now.
    pub fn is_migrating(&self) -> bool {
        self.migrating.load(std::sync::atomic::Ordering::Acquire)
    }

    /// The stack every commit on this branch goes through, opened over
    /// [`Self::branch`] when the branch was: it holds a layer for each
    /// the primary's schema declares and the `channel:` loopback. A
    /// clone shares the layers, so the one stack serves every writer and
    /// every reader of what their dispatches land.
    pub fn stack(&self) -> &Stack {
        &self.stack
    }

    /// Register the embedder's providers on the stack, once per
    /// `BranchState`: `provide` runs the first time, and a later call
    /// returns at once. The state is opened by whoever acquires the
    /// branch first, with no embedder state in hand, so the embedder
    /// registers here, when it first performs an effect on the branch,
    /// which is before any provider is looked up. A registration that
    /// fails is reported and leaves the state unprovided, so the next
    /// call tries again.
    pub fn provide_once<F>(&self, provide: F) -> Result<(), CommitError>
    where
        F: FnOnce(&Stack) -> Result<(), CommitError>,
    {
        use std::sync::atomic::Ordering;
        if self
            .provided
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return Ok(());
        }
        provide(&self.stack).inspect_err(|_| self.provided.store(false, Ordering::Release))
    }

    /// The per-branch transaction lock. A transaction takes it
    /// (`transactor().lock().await`) around its commit so concurrent
    /// transactions serialize instead of failing the head CAS. Sync does not
    /// participate — see the field docs.
    pub fn transactor(&self) -> &tokio::sync::Mutex<()> {
        &self.transactor
    }

    /// The stack's own `session:` layer, where the branch's session facts
    /// are: what the library's rules read `:in :session`. It is beside the
    /// branch and no part of it, so a read of [`Self::branch`] alone does
    /// not see it.
    pub fn session(&self) -> Ephemeral {
        let session = self.stack.session(&session_layer());
        session.expect("`session:` is a session layer")
    }

    /// Assert a [`Statement`] into the branch's session overlay
    /// ([`Self::session`]): ephemeral facts every read through the stack
    /// observes (queries, standing subscriptions) and nothing commits. The
    /// stack does not see a write into it, so this schedules the stack's
    /// poll ([`Stack::schedule_poll`]), which the next settle runs. A
    /// cardinality-one re-assert overwrites in place.
    ///
    /// The overlay holds facts only, so a statement that changes an asset
    /// is refused; that is a mistake in the caller, reported in the log.
    pub fn assert_overlay<S: Statement>(&self, claim: S) {
        if let Err(error) = self.session().assert(claim) {
            dialog_common::log!("overlay assert refused: {error}");
        }
        self.stack.schedule_poll();
    }

    /// Retract a [`Statement`] from the branch's session overlay. A
    /// statement that changes an asset is refused, as for
    /// [`assert_overlay`](Self::assert_overlay).
    pub fn retract_overlay<S: Statement>(&self, claim: S) {
        if let Err(error) = self.session().retract(claim) {
            dialog_common::log!("overlay retract refused: {error}");
        }
        self.stack.schedule_poll();
    }

    /// Drop every fact in the branch's session overlay but what dialog keeps
    /// there of the stack itself ([`is_own`]).
    pub fn clear_overlay(&self) {
        self.session().retain_entities(is_own);
        self.stack.schedule_poll();
    }

    /// Drop every connection on this branch, so each one's stream ends.
    ///
    /// Each listener owns its connection's sender; dropping it surfaces
    /// `None` on the receiver side, which ends the stream driving the
    /// SSE response body, so the in-flight fetch settles and drops its
    /// [`Subscriber`], and with it the dialog reader. Called from the
    /// worker's `onupdatefound` path so the old SW can be replaced —
    /// without this, the SW spec keeps the worker alive for as long as
    /// any open fetch still holds a stream.
    pub fn clear_subscribers(&self) {
        self.listeners.lock().clear();
    }

    /// Subscribe a fresh connection to `query`: a reader of the stack's
    /// subscription to it, registered now or attached to the one the
    /// stack holds. Its frames arrive once [`Self::settle`] (or the
    /// reactor's `run_scheduled_polls`) has delivered: the first is the
    /// whole result set.
    pub fn subscribe(&self, query: ConceptQuery, client: Option<String>, level: u32) -> Subscriber {
        let (sender, receiver) = mpsc::unbounded_channel();
        let connection = self.connect(query, client, level, sender);
        Subscriber::new(receiver, connection)
    }

    /// Attach a connection that already owns its channel: the adoption
    /// path for a subscription registered before this branch existed,
    /// whose sender is already wired to a stream the page is holding
    /// open. Its [`Connection`] is the one the waiting subscriber holds,
    /// handed its reader here; one already gone attaches nothing.
    pub(crate) fn adopt(&self, pending: crate::PendingSubscription) {
        let Some(connection) = pending.connection.upgrade() else {
            return;
        };
        connection.attach(self.stack.subscribe(Plan::new(pending.query)));
        self.listeners.lock().push(Listener {
            connection: Arc::downgrade(&connection),
            sender: pending.sender,
            client: pending.client,
            level: pending.level,
        });
    }

    /// Register a connection reading `query`, whose frames go into
    /// `sender`.
    pub fn connect(
        &self,
        query: ConceptQuery,
        client: Option<String>,
        level: u32,
        sender: mpsc::UnboundedSender<Bytes>,
    ) -> Arc<Connection> {
        let terms = query.terms.clone();
        let reader = self.stack.subscribe(Plan::new(query));
        let connection = Connection::new(Some(reader), terms);
        self.listeners.lock().push(Listener {
            connection: Arc::downgrade(&connection),
            sender,
            client,
            level,
        });
        connection
    }

    /// Drop every connection whose `client` tag fails `keep`; an
    /// untagged connection (`None`) is always kept. Dropping a
    /// connection's listener ends its client's stream, which drops the
    /// dialog reader the client held; a subscription left with no reader
    /// goes with it.
    ///
    /// This is the liveness-driven prune: a vanished client may never
    /// close its stream, so its connection would otherwise keep its
    /// subscription evaluating on every poll forever.
    pub fn retain_subscribers<F: Fn(&str) -> bool>(&self, keep: F) {
        self.listeners
            .lock()
            .retain(|listener| listener.client.as_deref().is_none_or(&keep));
    }

    /// The levels of this branch's live connections, in the order they
    /// were made.
    pub fn connection_levels(&self) -> Vec<u32> {
        self.listeners
            .lock()
            .iter()
            .filter(|listener| listener.connection.strong_count() > 0)
            .map(|listener| listener.level)
            .collect()
    }

    /// How many subscriptions the branch's stack holds that some
    /// connection still reads.
    pub fn subscriptions_held(&self) -> usize {
        self.stack.subscriptions_held()
    }

    /// Send every connection the frames the stack delivered it since its
    /// last delivery, subscription by subscription, lowest level first: a
    /// display's level is how many displays enclose it, so it learns of a
    /// change before the displays nested inside it do, and a parent that
    /// re-renders its children away first spares them a frame for an
    /// address it is replacing. A subscription shared across levels is
    /// delivered at its outermost reader's, to all its readers at once;
    /// the order subscriptions were first read breaks ties. A connection
    /// whose client has dropped it, or stopped listening, is pruned.
    pub fn deliver(&self) {
        if self.holds.load(std::sync::atomic::Ordering::Acquire) > 0 {
            return;
        }
        let mut listeners = self.listeners.lock();
        // Each listener's subscription, as the hash its connection reads
        // (a connection gone, or still waiting for its reader, has none).
        let hashes: Vec<Option<QueryHash>> = listeners
            .iter()
            .map(|listener| listener.connection.upgrade().and_then(|c| c.hash()))
            .collect();
        // Each subscription's rank: its outermost reader's level, then
        // where it was first read.
        let mut ranks: Vec<(Option<QueryHash>, u32, usize)> = Vec::new();
        for (index, (listener, hash)) in listeners.iter().zip(&hashes).enumerate() {
            match ranks
                .iter_mut()
                .find(|(seen, _, _)| seen == hash && hash.is_some())
            {
                Some((_, level, _)) => *level = (*level).min(listener.level),
                None => ranks.push((hash.clone(), listener.level, index)),
            }
        }
        let rank = |index: usize| {
            ranks
                .iter()
                .find(|(seen, _, first)| {
                    *first == index || (hashes[index].is_some() && *seen == hashes[index])
                })
                .map(|(_, level, first)| (*level, *first))
                .unwrap_or((u32::MAX, index))
        };
        let mut order: Vec<usize> = (0..listeners.len()).collect();
        order.sort_by_key(|index| rank(*index));
        let mut live = vec![true; listeners.len()];
        for index in order {
            live[index] = listeners[index].deliver();
        }
        let mut live = live.into_iter();
        listeners.retain(|_| live.next().unwrap_or(true));
        drop(listeners);
        self.delivered.send_modify(|count| *count += 1);
    }

    /// Told of each delivery: after a commit, a pull or a change of the
    /// overlay has gone to the branch's connections, and not while a
    /// [`DeliveryHold`] is alive. It says that something may have moved, not
    /// what.
    pub fn delivered(&self) -> tokio::sync::watch::Receiver<u64> {
        self.delivered.subscribe()
    }

    /// Settle the branch's stack, polling its subscriptions once if a
    /// write scheduled a poll ([`Stack::settle`]), then send every
    /// connection what it was delivered ([`Self::deliver`]). A
    /// connection attached to a subscription already evaluated has its
    /// result set waiting, and is sent it even when no poll was
    /// scheduled.
    ///
    /// A poll can await the network (a node still held remotely), and a
    /// write re-evaluates every subscription on the stack, so a slow one
    /// is named with what it serves.
    pub async fn settle<Env: SettleProvider>(&self, env: &Env) {
        const SLOW: web_time::Duration = web_time::Duration::from_millis(500);
        let started = web_time::Instant::now();
        if let Err(error) = self.stack.settle(env).await {
            dialog_common::log!(
                "[reactor] subscription poll on {} failed: {error:?}",
                self.branch.name()
            );
        }
        let elapsed = started.elapsed();
        if elapsed >= SLOW {
            dialog_common::log!(
                "[reactor] slow branch settle: {} subscriptions on {} elapsed_ms={}",
                self.stack.subscriptions_held(),
                self.branch.name(),
                elapsed.as_millis()
            );
        }
        self.deliver();
    }

    /// Drop every session-overlay fact recorded for entities that
    /// fail `keep` — the branch-level surface of
    /// [`Ephemeral::retain_entities`].
    /// Returns whether anything was removed; the caller schedules a
    /// poll when it was, so live subscribers observe the removal.
    pub fn retain_overlay_entities<F: FnMut(&Entity) -> bool>(&self, mut keep: F) -> bool {
        self.session()
            .retain_entities(|entity| is_own(entity) || keep(entity))
    }
}

/// Whether `entity` is a layer: what dialog says in `session:` of the stack
/// itself, the commands it can perform, the layers it made and the branch
/// `memory:` is. That is of this process and no session fact.
pub(crate) fn is_own(entity: &Entity) -> bool {
    let name = entity.as_str();
    let layers = ["session:", "channel:", "memory:"];
    layers.iter().any(|layer| name.starts_with(layer))
}
