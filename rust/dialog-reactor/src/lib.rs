//! [`Reactor`] — tonk's cache of dialog branches and their stacks.
//!
//! Consumers mutate branches through a chain (`reactor.repository(r)
//! .branch(b).transaction().assert(…).commit().perform(&op).await?`),
//! which commits through the branch's dialog stack.
//!
//! The reactor caches `Repository` and `Branch` handles, each branch
//! with the stack opened over it — first reference opens, subsequent
//! references reuse — so per-request load+open overhead is paid once
//! per repo/branch lifetime.
//!
//! Subscriptions are the stack's: one evaluation per query, shared by
//! its readers, polled when a write scheduled it and settled once per
//! request ([`Reactor::run_scheduled_polls`]). The reactor keeps only
//! what is tonk's: each client's connection, the wire frames it is sent,
//! and the subscriptions a page opened on a branch that does not exist
//! yet.

// Tests commit with the one-step publish, which fails on a lost race:
// a test's branch has no other writer to lose one to.
#![cfg_attr(test, allow(deprecated))]

use std::collections::HashMap;
use std::sync::Arc;

use dialog_capability::Principal as _;
use dialog_credentials::SignerCredential;
use parking_lot::{Mutex, RwLock};
use tonk_document::drawing::Shown;

mod branch;
mod command;
mod drawing;
mod env;
mod error;
mod export;
mod formula;
mod import;
pub mod intent;
pub use intent::{Interpretation, interpret};
mod overlay;
mod pull;
mod push;
mod query;
mod repository;
mod subscribe;
mod subscription;
mod transaction;

pub use branch::{
    BranchReference, BranchSession, BranchState, DeliveryHold, ProfileUpgrade, Upgraded, migrate,
};
pub use command::{Decode, Migrated, control, decode_concept, facts_entity};
pub use drawing::Easel;
pub use env::{
    BranchOpenProvider, CommitProvider, GetPutProvider, LoadProvider, PullProvider, PushProvider,
    SelectProvider, SettleProvider,
};
pub use error::ReactorError;
// `PendingSubscription` is declared in this module; re-exported here for
// symmetry with the other public reactor types.
pub use export::{Export, ExportError};
pub use formula::FormulaError;
pub use import::{Import, ImportError};
pub use overlay::{OverlayBuilder, OverlaySnapshot, OverlayWrite};
pub use pull::Pull;
pub use push::Push;
pub use query::QueryEffect;
pub use repository::{RepositoryReference, RepositoryState};
pub use subscribe::{Draw, Subscribe};
pub use subscription::{Connection, Frames, Plan, QueryHash, Subscriber};
/// On-the-wire `Conclusion` and `Query` — re-exported from
/// [`tonk_schema`] so consumers (browser clients, the consumer
/// elements) can deserialize without depending on this crate.
pub use tonk_schema::conclusion::{Conclusion, Frame, project};
pub use tonk_schema::query::Query;
pub use transaction::{Commit, Landed, TransactionBuilder, stamp};

/// A reactive layer over dialog branches. Owned by the consumer's
/// application state (e.g. the worker's `TonkState`).
pub struct Reactor {
    profile: SignerCredential,
    /// The key the profile's own repository is cached and named under:
    /// the profile's DID.
    profile_key: String,
    /// Serializes every subscription registration/adoption with terminal
    /// shutdown. Once closed, the gate never reopens: a registration that
    /// wins the lock is guaranteed to be drained by the following shutdown,
    /// while one that loses is refused instead of recreating a sender after
    /// the drain has passed it.
    subscription_lifecycle: SubscriptionLifecycle,
    /// Every repository acquired so far, by key. The profile's own is
    /// among them, under [`Self::profile_key`].
    repos: RwLock<HashMap<String, Arc<RepositoryState>>>,
    /// Subscriptions registered against a branch that does not exist
    /// yet, keyed by `(repository, branch)`.
    ///
    /// A repo this device has not replicated, or a branch not created
    /// yet, is an ABSENCE — the empty set — not an error. The subscriber
    /// is registered here and answered with an empty frame, and when
    /// [`BranchReference::acquire`] later materializes that exact
    /// `(repo, branch)` it adopts every pending subscription onto the
    /// real [`BranchState`] and polls once, so the standing query
    /// delivers its first real frame.
    ///
    /// Nothing polls or retries: registration is passive, and the
    /// hand-off is driven by the branch coming into existence. Both
    /// absences behave identically — a space joined in another tab and a
    /// branch created later both arrive through `acquire`.
    pending_subscriptions: Mutex<HashMap<(String, String), Vec<PendingSubscription>>>,
    /// The views to draw once their branch exists, as
    /// [`Self::pending_subscriptions`] waits for one.
    pending_easels: Mutex<HashMap<(String, String), Vec<std::sync::Weak<Easel>>>>,
}

/// A subscription waiting for its branch to exist. Holds everything
/// needed to attach it to the real [`BranchState`] once one appears.
pub struct PendingSubscription {
    /// The query to install when the branch materializes.
    pub query: dialog_query::ConceptQuery,
    /// The client this subscriber serves, for stale-client pruning.
    pub client: Option<String>,
    /// The consumer's nesting level — see [`Subscription::level`](crate::Subscription::level).
    pub level: u32,
    /// Sender the adopted connection's frames go into — already wired
    /// to the consumer's open SSE stream, which is why the hand-off is
    /// invisible to the page: it just starts receiving frames.
    pub sender: tokio::sync::mpsc::UnboundedSender<bytes::Bytes>,
    /// The connection the waiting [`Subscriber`] holds, handed its
    /// reader when the branch appears. Held weakly: a page that closed
    /// its stream meanwhile is adopted as nothing.
    pub connection: std::sync::Weak<Connection>,
}

/// One-way gate around the synchronous point where a subscriber sender is
/// installed. Kept separate from the reactor caches so its concurrency
/// contract can be tested without opening a profile or storage backend.
struct SubscriptionLifecycle {
    open: Mutex<bool>,
}

impl SubscriptionLifecycle {
    fn new() -> Self {
        Self {
            open: Mutex::new(true),
        }
    }

    fn register<T>(&self, install: impl FnOnce() -> T) -> Option<T> {
        let open = self.open.lock();
        if !*open {
            return None;
        }
        Some(install())
    }

    fn shutdown(&self, drain: impl FnOnce()) {
        let mut open = self.open.lock();
        *open = false;
        drain();
    }
}

impl Reactor {
    /// Construct a reactor over the given profile: the key of the peer
    /// whose home repository is the profile. The reactor doesn't own an
    /// operator — every effect takes one at `perform` time, matching
    /// dialog's command/perform pattern.
    pub fn new(profile: SignerCredential) -> Self {
        Self {
            profile_key: profile.did().to_string(),
            profile,
            subscription_lifecycle: SubscriptionLifecycle::new(),
            repos: RwLock::new(HashMap::new()),
            pending_subscriptions: Mutex::new(HashMap::new()),
            pending_easels: Mutex::new(HashMap::new()),
        }
    }

    /// Draw `shown` for a client once `branch` of `repo` exists: what
    /// [`Self::register_pending`] is to a query.
    pub fn draw_pending(
        &self,
        (repo, branch): (&str, &str),
        shown: Shown,
        client: Option<String>,
        level: u32,
        first: bytes::Bytes,
    ) -> Result<Subscriber, ReactorError> {
        let (sender, receiver) = tokio::sync::mpsc::unbounded_channel();
        let _ = sender.send(first);
        let easel = Easel::new(shown, client, level, sender);
        let waiting = Arc::downgrade(&easel);
        self.subscription_lifecycle
            .register(|| {
                let mut pending = self.pending_easels.lock();
                let pending = pending.entry((repo.to_owned(), branch.to_owned()));
                pending.or_default().push(waiting);
            })
            .ok_or(ReactorError::Shutdown)?;
        Ok(Subscriber::drawn(receiver, easel))
    }

    /// Register a subscription to `query` against a branch that does not
    /// exist yet, and return its [`Subscriber`], whose first frame is
    /// `first` (the page's notice that it waits).
    ///
    /// Passive: nothing polls, nothing retries. The entry sits until
    /// [`Self::adopt_pending`] is called with a matching `(repo, branch)`
    /// — which [`BranchReference::acquire`] does the moment that branch
    /// materializes, whether because a space was joined elsewhere or a
    /// branch was created.
    pub fn register_pending(
        &self,
        repo: &str,
        branch: &str,
        query: dialog_query::ConceptQuery,
        client: Option<String>,
        level: u32,
        first: bytes::Bytes,
    ) -> Result<Subscriber, ReactorError> {
        let (sender, receiver) = tokio::sync::mpsc::unbounded_channel();
        let _ = sender.send(first);
        let connection = Connection::waiting(query.terms.clone());
        let pending = PendingSubscription {
            query,
            client,
            level,
            sender,
            connection: Arc::downgrade(&connection),
        };
        self.subscription_lifecycle
            .register(|| {
                self.pending_subscriptions
                    .lock()
                    .entry((repo.to_owned(), branch.to_owned()))
                    .or_default()
                    .push(pending);
            })
            .ok_or(ReactorError::Shutdown)?;
        Ok(Subscriber::new(receiver, connection))
    }

    /// Install a subscriber on a materialized branch unless shutdown has
    /// terminally closed the subscription boundary.
    fn register_subscription(
        &self,
        session: &BranchSession,
        query: dialog_query::ConceptQuery,
        client: Option<String>,
        level: u32,
    ) -> Result<Subscriber, ReactorError> {
        self.subscription_lifecycle
            .register(|| session.subscribe(query, client, level))
            .ok_or(ReactorError::Shutdown)
    }

    /// Move every waiting subscriber onto a newly materialized branch.
    /// Adoption is registration too, so it uses the same gate as a fresh
    /// subscription; otherwise shutdown could drain the waiting room and a
    /// concurrent acquire could install one of its senders afterward.
    fn adopt_pending(&self, repo: &str, branch: &str, state: &Arc<BranchState>) {
        let _ = self.subscription_lifecycle.register(|| {
            let pending = self
                .pending_subscriptions
                .lock()
                .remove(&(repo.to_owned(), branch.to_owned()))
                .unwrap_or_default();
            let easels = self.pending_easels.lock();
            let easels = { easels }.remove(&(repo.to_owned(), branch.to_owned()));
            for easel in easels.unwrap_or_default() {
                state.adopt_easel(&easel);
            }
            if pending.is_empty() {
                return;
            }
            for pending in pending {
                state.adopt(pending);
            }
            // Each adoption registered or attached to a subscription;
            // a new one scheduled its first evaluation, which the next
            // settle runs and delivers.
            self.schedule_poll(Arc::clone(state));
        });
    }

    /// Schedule a poll of `state`'s subscriptions: a write the branch's
    /// stack did not see (a refresh or a pull that moved the head on the
    /// branch handle), so the next settle evaluates them
    /// ([`Stack::schedule_poll`]). A write through the stack, or into the
    /// session overlay through [`BranchState::assert_overlay`], schedules
    /// one itself. Cheap and sync: a flag.
    ///
    /// [`Stack::schedule_poll`]: dialog_repository::Stack::schedule_poll
    pub fn schedule_poll(&self, state: Arc<BranchState>) {
        state.stack().schedule_poll();
    }

    /// Settle every cached branch: poll each stack's subscriptions once
    /// if a write scheduled it, and send every connection what it was
    /// delivered ([`BranchState::settle`]). Called once a request's
    /// writes and its providers are done, so the writes of a turn cost
    /// one evaluation per subscription.
    ///
    /// Every branch is visited, not only the ones a poll was scheduled
    /// on: an effect settles its stack itself ([`Effect::perform`]), and
    /// what that delivered still has to be sent to the connections.
    ///
    /// [`Effect::perform`]: dialog_repository::Effect::perform
    pub async fn run_scheduled_polls<'a, Env: SettleProvider>(&'a self, env: &'a Env) {
        for state in self.cached_branch_states() {
            state.settle(env).await;
        }
    }

    /// Drop every cached handle and every active SSE subscriber
    /// so open response bodies finish. Called from the SW upgrade
    /// path so the old worker can be replaced.
    ///
    /// Walking the cache and explicitly dropping subscriber
    /// senders is the load-bearing step: the
    /// [`BranchState`](crate::BranchState) `Arc`s are
    /// shared with `SubscriptionPoll` futures still holding a
    /// reference, so removing the cache entry alone isn't enough.
    /// Clearing each branch's subscriber map drops every
    /// `mpsc::Sender`, which surfaces `None` on the receiver side
    /// and ends the SSE response stream regardless of who else
    /// holds the state.
    pub fn shutdown(&self) {
        self.subscription_lifecycle.shutdown(|| {
            // Pending subscriptions own the sender for an SSE response even
            // though their repository/branch has not materialized yet. They
            // are not reachable through either cache below, so drain them
            // explicitly or an absent-branch stream can keep the retiring
            // worker alive.
            self.pending_subscriptions.lock().clear();
            self.pending_easels.lock().clear();
            let repos = {
                let mut map = self.repos.write();
                std::mem::take(&mut *map)
            };
            // The profile's own repository is among them: the Hub
            // subscribes to its main branch, and that stream left open
            // would pin the outgoing worker in `waiting` on every update.
            for repo in repos.into_values() {
                let branches = {
                    let mut map = repo.branches().write();
                    std::mem::take(&mut *map)
                };
                for (_, branch) in branches {
                    branch.clear_subscribers();
                }
            }
        });
    }

    /// Drop one repository's cached handles and active subscribers —
    /// the per-repo analog of [`shutdown`](Self::shutdown). Used when a
    /// space is removed: the background sync sweep builds its repo set
    /// from this cache, so eviction is what actually stops the space
    /// from syncing, and clearing each branch's subscriber map ends its
    /// SSE streams (see `shutdown` for why removing the cache entry
    /// alone isn't enough). No-op when the repo isn't cached.
    pub fn evict(&self, name: &str) {
        let Some(repo) = self.repos.write().remove(name) else {
            return;
        };
        let branches = {
            let mut map = repo.branches().write();
            std::mem::take(&mut *map)
        };
        for (_, branch) in branches {
            branch.clear_subscribers();
        }
    }

    /// Reconcile the cached handle for `repo`/`branch` with durable
    /// storage after its upstream/remote wiring changed on a *separate*
    /// repository handle.
    ///
    /// A [`Branch`](dialog_repository::Branch) captures its `upstream`
    /// cell when first opened — e.g. during the standard-library seed,
    /// before any remote is attached. A later `set_upstream` on a
    /// freshly loaded handle publishes to durable storage but never
    /// touches that cached cell, so sync — which reads through this
    /// cache — sees no upstream and fails with `BranchHasNoUpstream`.
    /// [`Branch::refresh`](dialog_repository::Branch::refresh)
    /// re-resolves the head and upstream cells from durable storage IN
    /// PLACE on the cached handle, so everything hanging off it — the
    /// session overlay (a tab's `tonk:site` stamp, sync status), the
    /// registered subscriptions, the warm tree caches — survives
    /// untouched. An earlier version opened a fresh handle and swapped
    /// it into the cache; the swap adopted subscriptions but silently
    /// discarded the overlay (a fresh open mints an empty one), which
    /// surfaced as a space view stuck on its placeholder after the
    /// share flow wired a remote.
    ///
    /// No-op when the repo or branch isn't cached: the next `acquire`
    /// opens a fresh handle that already reflects durable state.
    pub async fn refresh_branch<Env>(
        &self,
        repo: &str,
        branch: &str,
        env: &Env,
    ) -> Result<(), ReactorError>
    where
        Env: BranchOpenProvider,
    {
        // Only a cached repository can hold a stale cached branch.
        let Some(repo_state) = self.repos.read().get(repo).map(Arc::clone) else {
            return Ok(());
        };
        // An uncached branch opens fresh on next acquire — already
        // current, nothing to reconcile.
        let Some(state) = repo_state.branches().read().get(branch).map(Arc::clone) else {
            return Ok(());
        };

        state
            .branch
            .refresh(env)
            .await
            .map_err(|e| ReactorError::BranchNotFound {
                repo: repo.to_owned(),
                branch: branch.to_owned(),
                reason: e.to_string(),
            })?;

        // The head or upstream may have moved, outside the stack: schedule
        // the branch's subscriptions. Nothing else polls on their behalf —
        // on a quiet branch no commit follows, and a live view would sit
        // on its stale state indefinitely after its space was wired to a
        // remote. The caller's next `run_scheduled_polls` settles this.
        self.schedule_poll(state);
        Ok(())
    }

    /// Snapshot every cached branch state, across every repository, the
    /// profile's own included. Used by liveness sweeps that
    /// reconcile per-client state (overlay facts, tagged subscribers)
    /// against the set of live clients — only cached branches can
    /// hold any, since both live on the in-memory [`BranchState`].
    pub fn cached_branch_states(&self) -> Vec<Arc<BranchState>> {
        let repos: Vec<Arc<RepositoryState>> = {
            let map = self.repos.read();
            map.values().cloned().collect()
        };
        repos
            .into_iter()
            .flat_map(|repo| {
                let branches = repo.branches().read();
                branches.values().cloned().collect::<Vec<_>>()
            })
            .collect()
    }

    /// Begin a chain scoped to the repository `name` is the key of.
    pub fn repository<'a>(&'a self, name: &'a str) -> RepositoryReference<'a> {
        RepositoryReference {
            reactor: self,
            name,
        }
    }

    /// Begin a chain scoped to the profile's own repository: the one
    /// [`Self::profile_key`] names, like any other.
    pub fn profile_repository(&self) -> RepositoryReference<'_> {
        self.repository(&self.profile_key)
    }

    /// The key the profile's own repository goes by: the profile's DID.
    pub fn profile_key(&self) -> &str {
        &self.profile_key
    }

    /// The keys of the cached repositories other than the profile's own:
    /// the spaces opened so far.
    pub fn spaces(&self) -> Vec<String> {
        self.repos
            .read()
            .keys()
            .filter(|key| key.as_str() != self.profile_key)
            .cloned()
            .collect()
    }

    /// Borrow the cache map. Public so the chain handles
    /// (`RepositoryReference::acquire`, `BranchReference::acquire`)
    /// can run their lookup-and-open logic directly without
    /// indirecting through helper methods.
    pub fn repos(&self) -> &RwLock<HashMap<String, Arc<RepositoryState>>> {
        &self.repos
    }

    /// Snapshot the cached state of the profile's own repository, if it
    /// was acquired.
    pub fn profile_repo_state(&self) -> Option<Arc<RepositoryState>> {
        self.repos.read().get(&self.profile_key).cloned()
    }

    /// Borrow the profile's key so chain handles can open
    /// repositories on cache miss.
    pub fn profile(&self) -> &SignerCredential {
        &self.profile
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod lifecycle_tests {
    use std::sync::{Arc, Barrier, mpsc};

    use super::SubscriptionLifecycle;

    /// A registration already inside the gate is drained before shutdown
    /// returns, while every later registration is rejected. The barriers keep
    /// the two operations overlapped so this exercises the interleaving that
    /// a sequential "retire, then reconnect" regression cannot cover.
    #[test]
    fn shutdown_is_atomic_with_subscription_registration() {
        let lifecycle = Arc::new(SubscriptionLifecycle::new());
        let release_registration = Arc::new(Barrier::new(2));
        let (entered_tx, entered_rx) = mpsc::channel();
        let (drained_tx, drained_rx) = mpsc::channel();

        let registering = {
            let lifecycle = Arc::clone(&lifecycle);
            let release_registration = Arc::clone(&release_registration);
            std::thread::spawn(move || {
                lifecycle.register(|| {
                    entered_tx.send(()).unwrap();
                    release_registration.wait();
                })
            })
        };
        entered_rx.recv().unwrap();

        let shutting_down = {
            let lifecycle = Arc::clone(&lifecycle);
            std::thread::spawn(move || lifecycle.shutdown(|| drained_tx.send(()).unwrap()))
        };

        release_registration.wait();
        assert_eq!(registering.join().unwrap(), Some(()));
        shutting_down.join().unwrap();
        drained_rx.recv().unwrap();
        assert_eq!(lifecycle.register(|| "late"), None);
    }
}
