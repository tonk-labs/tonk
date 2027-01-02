//! Account state on profile main: upstream configuration and trusted
//! hydration.
//!
//! The account is the upstream remote of the profile repository's main
//! branch — no separate repository exists. Configuration is
//! deliberately separate from readiness: the upstream may be set while
//! the remote is unavailable, and no account-state mutation API runs
//! until the trusted-base marker matches the signed descriptor.

use std::collections::HashSet;
use std::sync::Mutex;

use dialog_query::{Output as _, Query, Term};
use dialog_reactor::Libraries as _;
use dialog_reactor::trial::Asked;
use dialog_remote_ucan::UcanAddress;
use dialog_repository::{ConnectedReplica, Repository, SiteAddress, Upstream};
use dialog_ucan_core::DelegationChain;
use tonk_account::{
    AccountStateStatus, CreateGenesis, RemotePresence, probe_remote_main, publish_genesis_if_absent,
};
use tonk_common::log;
use tonk_schema::{AccountSealedInbox, Replica, SecretMessage, SeedKind, prelude::DidExt as _};
use zeroize::Zeroizing;

use crate::worker::TonkState;
use crate::{RepositoryError, TonkWorkerError};

/// Whether profile main is taking over an account's content right now.
///
/// A first contact with an account that has content withdraws this
/// device's own library from profile main, then pulls the account's
/// head over the network ([`hydrate_untrusted`]). Until the pull lands,
/// the branch carries no library: no route table, no views. A display
/// that opens in that window reads a built-in concept beside a missing
/// view and renders its notation fallback, which is the dump a person
/// who clicked anything during sign-in saw (BUG-351). A stream opened
/// while this is held answers `pending` until it lifts, the same notice
/// a branch that is not here yet gets, so the page shows it is waiting
/// rather than drawing what the half-made branch says.
///
/// Counted rather than a flag, so two overlapping sweeps keep it held
/// until both are done.
#[derive(Clone)]
pub(crate) struct ProfileHydration {
    held: std::sync::Arc<tokio::sync::watch::Sender<usize>>,
    /// The newest stamp each site asked for while held, by ticket: the
    /// stamps waiting all wake when the gate lifts, and only the newest
    /// may land, or a page clicked twice could end where it was first.
    loads: std::sync::Arc<Mutex<(u64, std::collections::HashMap<String, u64>)>>,
}

impl Default for ProfileHydration {
    fn default() -> Self {
        Self {
            held: std::sync::Arc::new(tokio::sync::watch::channel(0).0),
            loads: Default::default(),
        }
    }
}

impl ProfileHydration {
    /// Hold the gate until the returned guard drops.
    pub(crate) fn begin(&self) -> HydrationGuard {
        self.held.send_modify(|held| *held += 1);
        HydrationGuard(self.clone())
    }

    /// Whether a hydration holds the gate now.
    pub(crate) fn in_progress(&self) -> bool {
        *self.held.borrow() > 0
    }

    /// Wait until no hydration holds the gate.
    pub(crate) async fn settled(&self) {
        let mut held = self.held.subscribe();
        // The sender lives as long as this handle does, so the wait
        // ends only when the count reaches zero.
        let _ = held.wait_for(|held| *held == 0).await;
    }

    /// Wait out the gate for a stamp `site` asked for, answering whether
    /// it is still the newest the site asked for when the gate lifts.
    /// One that is not has been overtaken, and lands nothing.
    pub(crate) async fn defer_load(&self, site: &str) -> bool {
        let ticket = {
            let mut loads = self.loads.lock().unwrap_or_else(|held| held.into_inner());
            loads.0 += 1;
            let ticket = loads.0;
            loads.1.insert(site.to_owned(), ticket);
            ticket
        };
        self.settled().await;
        let mut loads = self.loads.lock().unwrap_or_else(|held| held.into_inner());
        if loads.1.get(site) == Some(&ticket) {
            loads.1.remove(site);
            true
        } else {
            false
        }
    }

    /// Retire any stamp `site` still has waiting: one asked for now,
    /// with the gate lifted, is newer than all of them.
    pub(crate) fn overtake_load(&self, site: &str) {
        self.loads
            .lock()
            .unwrap_or_else(|held| held.into_inner())
            .1
            .remove(site);
    }
}

/// Holds [`ProfileHydration`] for as long as it lives.
pub(crate) struct HydrationGuard(ProfileHydration);

impl Drop for HydrationGuard {
    fn drop(&mut self) {
        self.0
            .held
            .send_modify(|held| *held = held.saturating_sub(1));
    }
}

#[cfg(test)]
mod hydration_tests {
    use super::ProfileHydration;

    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    wasm_bindgen_test::wasm_bindgen_test_configure!(run_in_service_worker);

    /// A person who navigates twice while the account arrives lands where
    /// they went last: both stamps wait out the gate, and only the newer
    /// one lands when it lifts.
    #[dialog_common::test]
    async fn the_last_navigation_during_a_hydration_wins() {
        let hydration = ProfileHydration::default();
        let hydrating = hydration.begin();
        let first = hydration.defer_load("site:tab");
        let second = hydration.defer_load("site:tab");
        let elsewhere = hydration.defer_load("site:other-tab");
        let lift = async move {
            // Every stamp has asked before the gate lifts.
            drop(hydrating);
        };
        let (first, second, elsewhere, ()) =
            futures_util::future::join4(first, second, elsewhere, lift).await;
        assert!(!first, "the earlier navigation is overtaken");
        assert!(second, "the later navigation lands");
        assert!(elsewhere, "another tab's navigation is its own");
    }

    /// A stamp asked for once the gate has lifted is newer than any still
    /// waiting, which then land nothing.
    #[dialog_common::test]
    async fn a_navigation_after_the_hydration_overtakes_one_waiting() {
        let hydration = ProfileHydration::default();
        let hydrating = hydration.begin();
        let waiting = hydration.defer_load("site:tab");
        let later = async {
            drop(hydrating);
            hydration.overtake_load("site:tab");
        };
        let (landed, ()) = futures_util::future::join(waiting, later).await;
        assert!(!landed, "the waiting stamp is overtaken");
        assert!(!hydration.in_progress());
    }
}

/// Identity returned only after the trusted-base gate has passed.
#[allow(dead_code)]
#[derive(Debug, Clone)]
pub(crate) struct ReadyAccountBranch {
    pub(crate) key: String,
    pub(crate) subject: dialog_varsig::Did,
}

/// Read the trusted marker without mounting or contacting the remote.
async fn trusted_marker(tonk: &TonkState) -> Result<Option<Vec<u8>>, TonkWorkerError> {
    match tonk
        .profile
        .secrets()
        .site(
            crate::credential::branch_site(
                tonk_account::TRUSTED_BASE_CREDENTIAL_SITE,
                &tonk.active_branch,
            )
            .as_str(),
        )
        .load::<Vec<u8>>()
        .perform(&tonk.profile)
        .await
    {
        Ok(marker) => Ok(Some(marker)),
        Err(error) if crate::credential::is_missing(&error) => Ok(None),
        Err(error) => Err(TonkWorkerError::Internal(format!(
            "failed to load account trusted-base marker: {error}"
        ))),
    }
}

async fn mark_trusted(
    tonk: &TonkState,
    subject: &dialog_varsig::Did,
) -> Result<(), TonkWorkerError> {
    tonk.profile
        .secrets()
        .site(
            crate::credential::branch_site(
                tonk_account::TRUSTED_BASE_CREDENTIAL_SITE,
                &tonk.active_branch,
            )
            .as_str(),
        )
        .save(subject.as_str().as_bytes().to_vec())
        .perform(&tonk.profile)
        .await
        .map_err(|error| {
            TonkWorkerError::Internal(format!(
                "failed to save account trusted-base marker: {error}"
            ))
        })
}

/// Whether the trusted base already recorded names this account.
///
/// The account DID, not a descriptor hash: what the marker answers is
/// "did I trust a base for THIS account", and the subject is what says
/// which account.
fn marker_matches(marker: Option<&[u8]>, subject: &dialog_varsig::Did) -> bool {
    marker == Some(subject.as_str().as_bytes())
}

/// Where the account syncs.
///
/// The address the access service named at enrollment, when one is
/// recorded — that service is the authority on where it serves from.
/// Otherwise this deployment's own `/ucan/` endpoint: the origin
/// serving the page IS the access service that serves it, so a device
/// knows the address before it knows anything about an account, with
/// nothing fetched and nothing published to learn it.
pub(crate) async fn account_remote(tonk: &TonkState) -> Result<String, TonkWorkerError> {
    if let Some(address) = super::customer::provider_address(tonk).await {
        return Ok(address);
    }
    // What the email lookup resolved, before enrollment has recorded
    // anything: the account's own document naming where it syncs.
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    if let Some(address) = super::email_status::resolved_service() {
        return Ok(address);
    }
    // What the link named, which is where the linking party was
    // actually talking to the service.
    if let Some(remote) = super::account::attachment(tonk)
        .await
        .map(|record| record.address().to_owned())
    {
        return Ok(remote);
    }
    // This deployment's own endpoint. The origin serving the page IS
    // the access service that serves it, so a device knows where to
    // sync before it knows anything about an account.
    Ok(format!(
        "{}ucan/",
        super::customer::service_origin()?.as_str()
    ))
}

/// Whether this profile has an account to sync at all.
///
/// The attachment, not an address: every device can name an address
/// (its own origin, at worst), so the address does not say whether
/// there is an account behind it. The attachment does.
async fn account_configured(tonk: &TonkState) -> bool {
    super::account::attachment(tonk).await.is_some()
}

/// Current durable account-state status, without a network request.
pub(crate) async fn status(tonk: &TonkState) -> AccountStateStatus {
    let Ok(root) = super::identity::local_root(tonk).await else {
        return AccountStateStatus::Unconfigured;
    };
    if !account_configured(tonk).await {
        return AccountStateStatus::Unconfigured;
    }
    match trusted_marker(tonk).await {
        Ok(marker) if marker_matches(marker.as_deref(), &root.root_did) => {
            AccountStateStatus::Ready
        }
        Ok(_) => AccountStateStatus::Unhydrated,
        Err(error) => {
            log!("account trusted-base marker unreadable: {error}");
            AccountStateStatus::Unhydrated
        }
    }
}

/// The account routing keys, resolved once. Nothing is hidden behind
/// them any more — no repository exists — but the sync layer still
/// routes the account sweep by its key, and resolving the descriptor
/// costs a credential load plus a signature verification, so the
/// answer is cached between the few writes that change it.
///
/// The inner `None` means "not resolved yet". An empty set is a real
/// answer: this profile has no linked account.
#[derive(Default)]
pub struct AccountKeys(Mutex<Option<HashSet<String>>>);

impl AccountKeys {
    /// Forget the resolved answer, so the next lookup rebuilds it.
    ///
    /// Call this from anything that writes the account-link credential or
    /// indexes an account replica.
    pub(crate) fn invalidate(&self) {
        if let Ok(mut cached) = self.0.lock() {
            *cached = None;
        }
    }

    fn get(&self) -> Option<HashSet<String>> {
        self.0.lock().ok().and_then(|cached| cached.clone())
    }

    fn set(&self, keys: HashSet<String>) {
        if let Ok(mut cached) = self.0.lock() {
            *cached = Some(keys);
        }
    }
}

/// Whether `key` names this profile's account: the sync layer routes
/// the account sweep by its key, and the join path refuses to mount
/// the account subject as a user space.
pub(crate) async fn is_account_key(tonk: &TonkState, key: &str) -> bool {
    if let Some(keys) = tonk.account_keys.get() {
        return keys.contains(key);
    }
    let keys = resolve_account_keys(tonk).await;
    let matched = keys.contains(key);
    tonk.account_keys.set(keys);
    matched
}

/// Every routing key that names this profile's account. The account
/// subject IS the local root, so one key derives from it.
async fn resolve_account_keys(tonk: &TonkState) -> HashSet<String> {
    let mut keys = HashSet::new();
    // A retained historical root is provenance for this profile, not an
    // active account attachment. Once sign-out clears the provider and
    // account replicas, generic repository routing must stop reserving the
    // account key even though the root remains available for a later login.
    if super::account::provider(tonk).await.is_some()
        && let Ok(root) = super::identity::local_root(tonk).await
    {
        keys.insert(root.root_did.repo_key().to_owned());
    }
    keys
}

/// The account replica rows the profile repository indexes.
async fn account_replicas(tonk: &TonkState) -> Result<Vec<Replica>, TonkWorkerError> {
    let meta = tonk
        .reactor
        .profile_repository()
        .branch(&tonk.active_branch)
        .acquire(&tonk.operator)
        .await
        .map_err(|error| {
            TonkWorkerError::Internal(format!("failed to open the profile index: {error}"))
        })?;
    meta.handle()
        .query()
        .select(Query::<Replica> {
            this: Term::var("this"),
            subject: Term::var("subject"),
            profile: Term::var("profile"),
            kind: Term::from(Replica::account_kind()),
        })
        .perform(&tonk.operator)
        .try_vec()
        .await
        .map_err(|error| {
            TonkWorkerError::Internal(format!("failed to query account replicas: {error}"))
        })
}

/// The linked account's subject, read from the account replica the
/// profile repository indexes — the same remote registration sync draws
/// its pull population from (plan/Account model.md §5). Mounting the
/// account repository records it; unlink retracts it. There is no
/// separate linked flag: an attachment record without this replica is a
/// link that never completed, not a linked account.
///
/// `Err` is a transient index read failure, distinct from a readable
/// "no replica"; callers with a stored attachment may fall back to it
/// rather than signing the profile out on a flaky read.
pub(crate) async fn linked_account(
    tonk: &TonkState,
) -> Result<Option<dialog_varsig::Did>, TonkWorkerError> {
    Ok(account_replicas(tonk)
        .await?
        .into_iter()
        .find_map(|row| row.subject.0.to_string().parse::<dialog_varsig::Did>().ok()))
}

/// Whether `branch` pulls from the branch `name` of `remote`.
fn tracks(branch: &dialog_repository::Branch, remote: &ConnectedReplica, name: &str) -> bool {
    branch.pulls().iter().any(|upstream| {
        matches!(upstream, Upstream::Remote { remote: tracked, branch, .. }
            if tracked.same(remote) && branch == name)
    })
}

/// Point profile main at the account: the account is the upstream
/// remote of the profile repository's main branch (`Account model.md`
/// §5 in its literal form), not a separate repository. The subject-
/// different remote resolves against the account's DID — the same
/// shape [`adopt_account_access`] gives the access branch.
///
/// The returned key is the account's *routing* key: it still names the
/// account in the sync drain and dirty-marking, but no repository —
/// and no database — exists behind it any more.
async fn configure_account_upstream(
    tonk: &TonkState,
    subject: &dialog_varsig::Did,
) -> Result<String, TonkWorkerError> {
    let subject = subject.clone();
    let key = subject.repo_key().to_owned();
    let address = SiteAddress::from(UcanAddress::new(account_remote(tonk).await?.as_str()));
    let remote = tonk_account::peer::connect(address.clone(), subject.clone(), &tonk.operator)
        .await
        .map_err(|error| {
            TonkWorkerError::Internal(format!("failed to configure the account remote: {error}"))
        })?;

    // The REACTOR's cached session, not a fresh handle. A branch handle
    // captures its upstream cell when first opened, and the reactor's
    // profile-main session opens early — boot chores, enrollment fact
    // writes — before any account remote exists. Setting the upstream on
    // a separately opened handle published it durably but left the
    // cached cell empty, so every sweep's pull and push through the
    // reactor answered `Branch main has no upstream` FOREVER: the exact
    // wedge that left a signed-up browser watching its 403s turn into
    // 200s with nothing able to hydrate. Performed on the cached handle,
    // the write lands in both places at once.
    let session = tonk
        .reactor
        .profile_repository()
        .branch(&tonk.active_branch)
        .acquire(&tonk.operator)
        .await
        .map_err(|error| {
            TonkWorkerError::Internal(format!("failed to open profile main branch: {error}"))
        })?;
    let branch = session.handle();
    let remote_branch = remote
        .branch(tonk_account::MAIN_BRANCH)
        .open()
        .perform(&tonk.operator)
        .await
        .map_err(|error| {
            TonkWorkerError::Internal(format!("failed to open account remote branch: {error}"))
        })?;

    // A branch not yet tracking the linked account's main does now, in
    // place of what it tracked before: with a linked account, the account
    // IS profile main's upstream by definition, and an earlier link's (a
    // previous provider address, or an account this profile has since
    // left) is no longer synced with.
    match tracks(branch, &remote, tonk_account::MAIN_BRANCH) {
        true => {}
        false => tonk_account::peer::repoint_upstream(branch, &remote_branch, &tonk.operator)
            .await
            .map_err(|error| {
                TonkWorkerError::Internal(format!("failed to set profile main upstream: {error}"))
            })?,
    }

    record_account_replica(tonk, &subject, &address).await?;
    Ok(key)
}

/// Index the account replica on profile main. The row keeps the sync
/// drain's routing contract — the account key still schedules the
/// account sweep — and the linked-state signal reads it.
async fn record_account_replica(
    tonk: &TonkState,
    subject: &dialog_varsig::Did,
    address: &SiteAddress,
) -> Result<(), TonkWorkerError> {
    let replica = Replica::account(tonk.profile.did(), subject.clone());
    let remote_name = tonk_account::account_remote_name(subject.as_str());
    let remote = replica.remote(remote_name.as_str(), subject.clone(), address);
    let tracked = remote.branch(tonk_account::MAIN_BRANCH);

    // Re-asserted on every sweep, on purpose. A guard that skipped the
    // write when the rows were already present cost a real-browser
    // regression (the Hub's account label no longer followed a rename
    // on a second account) and saved only a reactor transaction dialog
    // finds to be a no-op. What the write path does besides writing,
    // the cache invalidation and the poll drain below, is load-bearing.

    tonk.reactor
        .profile_repository()
        .branch(&tonk.active_branch)
        .transaction()
        .assert(replica.clone())
        .assert(replica.branch(tonk_account::MAIN_BRANCH))
        .assert(remote)
        .assert(tracked.clone())
        .assert(
            replica
                .branch(tonk_account::MAIN_BRANCH)
                .set_upstream(&tracked),
        )
        .commit()
        .perform(&tonk.operator)
        .await
        .map_err(|error| {
            TonkWorkerError::Internal(format!("failed to index the account replica: {error}"))
        })?;
    // The index the routing-key fallback reads just gained a row; a resolve
    // that ran during an earlier transient read failure cached an empty set,
    // and only this clears it.
    tonk.account_keys.invalidate();
    tonk.reactor.run_scheduled_polls(&tonk.operator).await;

    record_account_branch(tonk, subject, address).await;
    Ok(())
}

/// Record the account as a branch of the profile repository, and make
/// it the active one when the profile has none.
///
/// The link written above indexes the account replica on profile main,
/// which is what the sync drain routes by. This records the same link
/// the way the DATA model describes it: a branch of the profile
/// repository that follows a branch on the peer serving the account.
///
/// On `meta`, which never replicates — which branch this device is on
/// is nobody else's business.
///
/// Best-effort. The account is linked either way; what fails here is
/// the branch bookkeeping a view reads, not the link itself.
pub(crate) async fn record_account_branch(
    tonk: &TonkState,
    account: &dialog_varsig::Did,
    address: &SiteAddress,
) {
    use tonk_schema::{Branch as MetaBranch, BranchUpstream, PeerAddress, ReplicaActiveBranch};

    let profile_did = tonk.profile.did();
    let replica = Replica::new(profile_did.clone(), profile_did);

    // The branch this profile is on takes the account: `main` on a fresh
    // device, or the upstream-less branch a sign-out landed on.
    let local = MetaBranch::new(&replica, tonk.active_branch.as_str());

    // The peer serving the account holds its own replica of it, keyed by
    // the `did:web` its address names so that peer's address is one fact
    // however many accounts it serves; the branch we follow is that
    // replica's main. An address naming no host keys the replica on the
    // account itself, and records no address.
    let peer = tonk_schema::peer_of(address).unwrap_or_else(|| account.clone());
    let served = Replica::new(peer, account.clone());
    let upstream = MetaBranch::new(&served, tonk_account::MAIN_BRANCH);

    let mut transaction = tonk
        .reactor
        .profile_repository()
        .branch(crate::router::repository::META_BRANCH)
        .transaction()
        .assert(served)
        .assert(upstream.clone())
        .assert(local.clone())
        .assert(BranchUpstream::new(&local, &upstream));

    // Only a profile with no active branch on record takes one here.
    // This runs from the detached account catch-up, which holds the
    // state it started with: by the time it gets here a sign-out, or an
    // added account, may have moved the profile to a branch following
    // nothing, and asserting this state's branch would move it back.
    // Every later move is `set_active_branch`'s or `leave_account`'s.
    if super::profile::active_branch(tonk).await.is_none() {
        transaction = transaction.assert(ReplicaActiveBranch::new(&replica, &local));
    }

    // Where the serving peer answers, keyed by the `did:web` its
    // endpoint names rather than by this account: a service serving
    // several accounts is then one peer with one address, and changing
    // it is one write. An address naming no host records nothing —
    // there is no peer to attribute it to.
    if let Some(reachable) = PeerAddress::served_by(address) {
        transaction = transaction.assert(reachable);
    }

    if let Err(error) = transaction.commit().perform(&tonk.operator).await {
        log!("account branch not recorded: {error}");
    }
}

/// Refuse an account whose head a newer version of tonk wrote, before
/// anything here is changed for it. The pull would refuse it too, but only
/// after this device's library was withdrawn, and nothing brings that back:
/// a held account is not swept again until the app is updated.
fn readable_account_head(
    tonk: &TonkState,
    head: &dialog_repository::Revision,
) -> Result<(), TonkWorkerError> {
    head.readable().map_err(|error| {
        tonk.sync_queue.hold_account_on(&error);
        TonkWorkerError::Internal(format!("the account cannot be read: {error}"))
    })
}

/// Refuse an account an earlier release wrote, before anything here is changed
/// for it, unless its person asked for its move ([`asks_for_account`]), which a
/// trial has nobody do. Its head taken in, profile main would be of that
/// release too, and the person could neither go on nor sign out.
fn may_take_account(
    tonk: &TonkState,
    branch: &dialog_repository::Branch,
    head: &dialog_repository::Revision,
) -> Result<(), TonkWorkerError> {
    let asked = Asked::of(branch);
    dialog_reactor::trial::takes(&super::library::Shipped, &asked, head).map_err(|error| {
        tonk.sync_queue.hold_earlier_account();
        super::transact::reactor_to_error(error)
    })
}

/// The error of a first contact that got no head from the account. Dialog
/// refuses the head of a newer version of tonk where it's fetched, so that is
/// where the account is held too.
fn unreached_account(tonk: &TonkState, error: &tonk_account::RemoteError) -> TonkWorkerError {
    tonk.sync_queue.hold_account_on(error);
    TonkWorkerError::Internal(error.to_string())
}

/// Withdraw this device's own library installation ahead of a first
/// contact with an account that has content, so the merge carries the
/// device's own facts and not a second copy of the library. Best-effort:
/// a failure leaves the reconcile after the pull to repair the
/// duplicate the old way, at the cost of the changelog reads it makes.
async fn retract_library_before_first_contact(tonk: &TonkState) {
    match super::repository::retract_local_profile_library(tonk).await {
        Ok(retracted) if retracted.installations > 0 => log!(
            "withdrew {} local profile-library installation(s), {} claims, ahead of the account's",
            retracted.installations,
            retracted.claims
        ),
        Ok(_) => {}
        Err(error) => {
            log!("the local profile library was not withdrawn before first contact: {error}")
        }
    }
}

/// Move the head a pull just gave profile main to this release's layout,
/// before the views over it are polled. The account's head was pushed by
/// the release the other devices run, so on first contact with an account
/// that has content, and on a sweep that adopts what another device
/// pushed since, profile main is laid out the earlier way until something
/// moves it; a display polled against it meanwhile reads definitions this
/// release does not match and shows its model missing. Nothing to move is
/// one root read; a failure is logged by the gate and the sweep goes on.
async fn migrate_adopted_profile_head(tonk: &TonkState) {
    // Logged where it fails, and tried again by the next sweep.
    let _ = move_account(tonk).await;
}

/// Move the profile's branch where an earlier release left it, pulled first.
/// A page that asks for the same is waited for.
async fn move_account(tonk: &TonkState) -> Result<(), dialog_reactor::ReactorError> {
    let profile = tonk.reactor.profile_repository();
    let branch = profile.branch(&tonk.active_branch);
    // The pull went by the handle, so the reactor doesn't know that the
    // server answers again: a move that waited for it is due now.
    if let Ok(session) = branch.acquire(&tonk.operator).await {
        session.state.retry_migration();
    }
    super::query::migrate_while_opening(tonk, branch).await
}

/// Whether the account has to be moved, and its server asked first.
pub(crate) async fn account_waits(tonk: &TonkState) -> bool {
    let profile = tonk.reactor.profile_repository();
    let branch = profile.branch(&tonk.active_branch);
    matches!(branch.moves_with_server(&tonk.operator).await, Ok(true))
}

/// Move the account where that waits for its server, and nothing otherwise. A
/// failure is logged by the gate, and what was asked for goes on without it.
pub(crate) async fn move_waiting_account(tonk: &TonkState) {
    if account_waits(tonk).await {
        let _ = move_account(tonk).await;
    }
}

async fn hydrate_untrusted(tonk: &TonkState) -> Result<(), TonkWorkerError> {
    account_may_sync(tonk).await?;
    // Held from before the library is withdrawn until the pulled head
    // has been moved to this release's layout: every state between is
    // one no page should draw.
    let _hydrating = tonk.profile_hydration.begin();
    let session = tonk
        .reactor
        .profile_repository()
        .branch(&tonk.active_branch)
        .acquire(&tonk.operator)
        .await
        .map_err(|error| TonkWorkerError::Internal(error.to_string()))?;
    // The gate covers streams opened from here on; this covers the ones
    // already open. What they would be sent between withdrawing the
    // library and the pull bringing the account's queues instead, and
    // reaches them as one net change when this drops: a view withdrawn
    // and restored is not sent at all.
    let held = session.state.hold_delivery();
    let hydrated = take_over_account(tonk, &session).await;
    // The pull moves the head on the branch handle, which only schedules
    // a poll. Run it while the hold is on, so what queued ends on the
    // branch as it now stands; released before that poll, the queue
    // would end on the withdrawal, and every reader would be sent the
    // library gone.
    tonk.reactor
        .schedule_poll(std::sync::Arc::clone(&session.state));
    session.state.settle(&tonk.operator).await;
    drop(held);
    if asks_for_account(tonk, session.handle()) {
        // The pages open on this device's own profile end, and each that
        // opens again is told that the account has to be moved.
        session.state.ask_person();
        session.state.clear_subscribers();
    }
    hydrated
}

/// Whether the account signed in to here waits for its person to have it
/// moved: an earlier release wrote it, and nothing of it is here yet. `branch`
/// is the one that follows it.
pub(crate) fn asks_for_account(tonk: &TonkState, branch: &dialog_repository::Branch) -> bool {
    dialog_reactor::trial::build() == dialog_reactor::trial::Build::Release
        && tonk.sync_queue.is_account_earlier()
        && !super::library::Shipped.converts(&Asked::of(branch))
}

/// Take in the account that [`asks_for_account`], and move it: its person
/// asked for that.
///
/// # Errors
///
/// Where it was not taken in. The next sweep tries again.
pub(crate) async fn take_asked_account(
    tonk: &TonkState,
    branch: &dialog_repository::Branch,
) -> Result<(), TonkWorkerError> {
    super::library::convert(branch);
    tonk.sync_queue.admit_earlier_account();
    match ensure_account_state(tonk).await {
        AccountStateStatus::Ready => Ok(()),
        _ => Err(TonkWorkerError::Internal(
            "the account could not be fetched".to_owned(),
        )),
    }
}

/// The body of [`hydrate_untrusted`], run while it holds the profile
/// branch's delivery.
async fn take_over_account(
    tonk: &TonkState,
    session: &dialog_reactor::BranchSession,
) -> Result<(), TonkWorkerError> {
    // The branch follows the account's replica at the peer serving it.
    let (remote, met) = match tonk_account::peer::upstream(session.handle()) {
        Some(Upstream::Remote { remote, tree, .. }) => (remote, tree.is_some()),
        _ => {
            return Err(TonkWorkerError::Internal(
                "the profile branch follows no account remote".to_string(),
            ));
        }
    };
    let remote = remote
        .branch(tonk_account::MAIN_BRANCH)
        .open()
        .perform(&tonk.operator)
        .await
        .map_err(|error| TonkWorkerError::Internal(error.to_string()))?;

    match probe_remote_main(&remote, &tonk.operator).await {
        Ok(RemotePresence::Present(head)) => {
            readable_account_head(tonk, &head)?;
            may_take_account(tonk, session.handle(), &head)?;
            let moves = head.format.await_migration();
            if moves {
                session.state.come_to(dialog_reactor::Step::Fetching);
            }
            // The account has content, so it has a library: this
            // device's own installation must not ride the merge (see
            // `retract_local_profile_library`).
            // One that has synced with the account holds what both agreed on,
            // as after the move of what an earlier release wrote. The pull
            // brings nothing of that back.
            if !met {
                retract_library_before_first_contact(tonk).await;
            }
            // Adopt the head and materialize the OPERATIONAL regions:
            // the entity/attribute/value indexes and the blob index.
            // That is every fact the branch holds — every delegation
            // included — so authorization reads entirely locally, while
            // history and coverage stay by reference. Those are the
            // regions that grow with every edit ever made rather than
            // with the live fact count, and no read path can reach
            // them.
            session
                .handle()
                .pull(dialog_repository::Download::Operational)
                .perform(&tonk.operator)
                .await
                .map_err(|error| {
                    if moves {
                        session.state.end_move();
                    }
                    tonk.sync_queue.hold_account_on(&error);
                    TonkWorkerError::Internal(format!(
                        "failed to hydrate the account into profile main: {error}"
                    ))
                })?;
            migrate_adopted_profile_head(tonk).await;
        }
        Ok(RemotePresence::Absent) => {
            tonk.reactor
                .profile_repository()
                .branch(&tonk.active_branch)
                .transaction()
                .commit()
                .perform(&tonk.operator)
                .await
                .map_err(|error| {
                    TonkWorkerError::Internal(format!(
                        "failed to commit the account genesis base: {error}"
                    ))
                })?;
            match publish_genesis_if_absent(session.handle(), &remote, &tonk.operator).await {
                Ok(CreateGenesis::Winner(_)) => {}
                // Adopt the winner by pulling: the pull integrates the
                // established head AND records it as this branch's sync
                // base, so the next push fast-forwards instead of CASing
                // against an empty upstream. Reads resolve missing blocks
                // through the configured remote. Covered by
                // `it_adopts_a_losing_candidate_onto_the_winners_content`
                // in tonk-access-service's `account_remote` tests.
                Ok(CreateGenesis::Loser(head)) => {
                    readable_account_head(tonk, &head)?;
                    may_take_account(tonk, session.handle(), &head)?;
                    // Another device won the genesis race, and its
                    // content carries its library.
                    if !met {
                        retract_library_before_first_contact(tonk).await;
                    }
                    session
                        .handle()
                        .pull(dialog_repository::Download::Everything)
                        .perform(&tonk.operator)
                        .await
                        .map(|_| ())
                        .map_err(|error| {
                            tonk.sync_queue.hold_account_on(&error);
                            TonkWorkerError::Internal(format!(
                                "failed to adopt winning account genesis: {error}"
                            ))
                        })?;
                    migrate_adopted_profile_head(tonk).await;
                }
                Err(error) => return Err(unreached_account(tonk, &error)),
            }
        }
        Err(error) => return Err(unreached_account(tonk, &error)),
    }
    // First contact can adopt the remote tree, including an obsolete grant
    // for this device that persist_root already removed locally. Restore the
    // canonical local grant before marking this base trusted or using it to
    // authorize convergence and publication. This also covers a lost genesis
    // race, where the winning account becomes our first trusted base.
    let root = super::identity::local_root(tonk).await?;
    super::identity::reconcile_root_delegation(tonk, &root.delegation).await
}

/// Reconcile profile main against the account upstream: pull, project,
/// push.
///
/// This is the account's whole sweep. It is deliberately not the
/// generic per-branch [`sync`](crate::router::sync) route: the account
/// has no pause preference to honor and no status chip to stamp, and
/// routing it through both would pull and push it twice per heartbeat.
///
/// `Err` names the step that did not land, so the caller can report a sweep
/// worth retrying. Convergence failing is not one of those: it is per-space and
/// keeps its own retry list, so it is logged and the sweep still counts.
/// Push profile main to the account remote.
///
/// Split out because both sweep arms need it: the ready arm as the tail
/// of `sync_ready`, and the hydrate arm as the step that publishes what
/// hydration just established. Only these two paths push profile main —
/// the generic per-branch sync returns before it reaches the account
/// key — so a sweep that skips this leaves local facts unpublished.
pub(crate) async fn push_account_main(tonk: &TonkState) -> Result<(), String> {
    try_push_account_main(tonk)
        .await
        .map_err(|error| format!("account push failed: {error}"))
}

/// [`push_account_main`], answering the push's own refusal so a caller
/// can tell one that is out of date from any other.
async fn try_push_account_main(tonk: &TonkState) -> Result<(), PushRefused> {
    let session = tonk
        .reactor
        .profile_repository()
        .branch(&tonk.active_branch)
        .acquire(&tonk.operator)
        .await
        .map_err(|error| PushRefused::Other(format!("account branch unavailable: {error}")))?;
    if let Err(error) = account_may_sync(tonk).await {
        return Err(PushRefused::Other(error.to_string()));
    }
    let pushed = session.handle().push().perform(&tonk.operator).await;
    // Whether this push was served is the registration state, said by
    // the only party that knows. Nothing polls for it: an unactivated
    // account is refused here on every drain, and activation is that
    // refusal turning into a success.
    //
    // The refusal is read out here, before any await: an `&dyn Error` is
    // not `Send`, and holding one across a suspension point would make
    // every caller's future non-`Send` — which natively is every axum
    // handler that reaches this.
    let declined = pushed
        .as_ref()
        .err()
        .and_then(|error| super::sync::authorization_reason(error))
        .cloned();
    observe_registration(tonk, declined).await;
    pushed.map_err(|error| {
        tonk.sync_queue.hold_account_on(&error);
        if super::sync::is_push_out_of_date(&error) {
            PushRefused::OutOfDate(error.to_string())
        } else {
            PushRefused::Other(error.to_string())
        }
    })?;
    Ok(())
}

/// Why profile main was not pushed.
#[derive(Debug)]
enum PushRefused {
    /// Upstream holds a head this branch has not merged.
    OutOfDate(String),
    Other(String),
}

impl std::fmt::Display for PushRefused {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::OutOfDate(error) | Self::Other(error) => formatter.write_str(error),
        }
    }
}

/// Push profile main to the account remote, pulling first only when
/// upstream has moved past it.
///
/// What a device leaving the account publishes on its way out. When no
/// other device pushed since its last sweep, the push lands as it is.
/// Otherwise it is refused as out of date, and the device merges what
/// the others pushed and pushes again. The pull materializes the
/// operational regions only, as the sweep's does.
///
/// The push goes first because the pull is the expensive half: it walks
/// the whole operational tree of the adopted head, and every node this
/// device lacks costs a round trip to the account service and another to
/// storage, one after another. On an account in use for weeks that was
/// nearly a minute of every sign-out, spent to merge nothing.
///
/// The profile's own secrets commit to this branch through the profile's
/// handle rather than the reactor's, so the reactor's handle is refreshed
/// first: a push or pull from a stale head cannot publish.
pub(crate) async fn pull_and_push_account_main(tonk: &TonkState) -> Result<Published, String> {
    let mut timing = super::link_timing::LinkTiming::new("account-pull-and-push", "refresh");
    let session = tonk
        .reactor
        .profile_repository()
        .branch(&tonk.active_branch)
        .acquire(&tonk.operator)
        .await
        .map_err(|error| format!("account branch unavailable: {error}"))?;
    session
        .handle()
        .refresh(&tonk.operator)
        .await
        .map_err(|error| format!("account branch head unreadable: {error}"))?;
    // What the push will diff: everything between the sync point recorded
    // for each upstream and the head ships, so an old sync point names a
    // backlog of commits no sweep pushed. More than one upstream means
    // blocks held by reference are probed one by one.
    {
        let handle = session.handle();
        let bases: Vec<_> = handle
            .pushes()
            .iter()
            .map(|upstream| upstream.tree().cloned())
            .collect();
        log!(
            "account push: head={:?} sync points={bases:?}",
            handle.revision().map(|revision| revision.tree)
        );
    }
    timing.next("push");
    match try_push_account_main(tonk).await {
        Ok(()) => return Ok(Published::Pushed),
        Err(PushRefused::OutOfDate(error)) => {
            log!("account push is out of date, pulling first: {error}");
        }
        Err(PushRefused::Other(error)) => return Err(format!("account push failed: {error}")),
    }
    // The account may never have been looked at since this worker started.
    if !super::library::Shipped.converts(&Asked::of(session.handle())) {
        timing.next("look");
        let heads = session.handle().fetch().perform(&tonk.operator).await;
        let heads = heads.map_err(|error| format!("account fetch failed: {error}"))?;
        for head in heads.iter().filter_map(|fetched| fetched.revision.as_ref()) {
            may_take_account(tonk, session.handle(), head).map_err(|error| error.to_string())?;
        }
    }
    timing.next("pull");
    session
        .handle()
        .pull(dialog_repository::Download::Operational)
        .perform(&tonk.operator)
        .await
        .map_err(|error| {
            tonk.sync_queue.hold_account_on(&error);
            format!("account pull failed: {error}")
        })?;
    timing.next("migrate");
    migrate_adopted_profile_head(tonk).await;
    timing.next("push-after-pull");
    push_account_main(tonk).await?;
    Ok(Published::PulledAndPushed)
}

/// How [`pull_and_push_account_main`] published profile main.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Published {
    /// Upstream had not moved, so the push landed as it was.
    Pushed,
    /// Upstream had moved, so its head was merged before pushing.
    PulledAndPushed,
}

/// Preserve both retryable failures when library repair and account push fail
/// in the same sweep.
fn finish_account_sweep(
    reconciliation: Result<super::repository::ProfileLibraryOutcome, RepositoryError>,
    push: Result<(), String>,
) -> Result<(), String> {
    let reconciliation = reconciliation.map_err(|error| format!("profile library: {error}"));
    match (reconciliation, push) {
        (Ok(_), Ok(())) => Ok(()),
        (Err(error), Ok(())) | (Ok(_), Err(error)) => Err(error),
        (Err(reconciliation), Err(push)) => Err(format!("{reconciliation}; {push}")),
    }
}

/// What a push outcome says about registration, if anything.
///
/// `None` means it said nothing and no fact should be written. That is
/// the common answer: most pushes succeed for reasons unrelated to
/// registration, and most failures are offline or a lapsed session.
///
/// Success only means activation for an account that had been told it
/// was waiting. Writing `Active` from every successful push would
/// fabricate a registration for accounts that never had one.
fn observed_status(
    declined: Option<&dialog_capability::access::AuthorizeError>,
    was_awaiting: bool,
) -> Option<tonk_account::customer::CustomerStatus> {
    use dialog_capability::access::{AuthorizeError, Recourse};
    use tonk_account::customer::CustomerStatus;

    match declined {
        None => was_awaiting.then_some(CustomerStatus::Active),
        Some(AuthorizeError::Declined { recourse, .. }) => Some(match recourse {
            // Still waiting on the email. Worth writing even when this
            // device already believed it: another device may have
            // enrolled, and this is how that reaches here.
            Recourse::Retry => CustomerStatus::Registered,
            Recourse::None => CustomerStatus::Suspended,
        }),
        // Every other refusal is about the proof, not the registration.
        Some(_) => None,
    }
}

/// Record what the remote just said about this account's registration.
///
/// Reads both directions, not only the clearing one: an account
/// suspended after it was active is refused where it used to be served,
/// and a status that only ever moved forward would leave every device
/// believing it still syncs.
///
/// Best-effort throughout. This is an observation ridden along on a sync
/// that has already done its job, so a failure to record must not turn a
/// successful push into a failed one.
async fn observe_registration(
    tonk: &TonkState,
    declined: Option<dialog_capability::access::AuthorizeError>,
) {
    let was_awaiting = matches!(
        super::customer::registration(tonk).await,
        super::customer::Registration::AwaitingActivation { .. }
    );
    let Some(observed) = observed_status(declined.as_ref(), was_awaiting) else {
        return;
    };

    // The address rides along because `record_customer_status` writes
    // the whole fact; it is not being changed here. No recorded address
    // means no enrollment on this device, and nothing to complete — an
    // account still on its onboarding standin has no registration to
    // observe, and `:account/onboarding` is what represents it.
    //
    // `account_registration` now reports a blank address as `None`, so
    // this guard sees the state it was always written for: it used to
    // read `Some("")` as an address and write the blank back on every
    // sweep, which is how an emailless registration kept re-creating
    // itself.
    let email = match super::customer::registration(tonk).await {
        super::customer::Registration::AwaitingActivation { email } => email,
        _ => match super::customer::account_registration(tonk).await.email {
            Some(email) => email,
            None => return,
        },
    };
    if let Err(error) = super::customer::record_customer_status(tonk, observed, &email, None).await
    {
        log!("registration observation not recorded: {error}");
    }
}

/// Whether a sweep uploads what it made durable before it answers.
///
/// The sync heartbeat pushes: it is the background, and the push is what
/// it is for. A sweep that a page is waiting on (the login, the account
/// status read, a profile switch, boot) does not: everything the page
/// needs is local once the pull and the convergence have run, so it
/// answers first. The login then pushes right behind its answer
/// ([`push_after_answer`]); everything else leaves the push to the
/// heartbeat that follows within seconds. Before this the passkey login
/// held its answer until the last PUT of the push had landed, which on a
/// cold account was longer than the pull itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Publish {
    /// Push before answering.
    Now,
    /// Answer first; the caller or the heartbeat pushes.
    Later,
}

/// Push profile main behind an answer already on its way.
///
/// The login's sweep answers before it pushes ([`Publish::Later`]) so the
/// page is not held for the upload; this is the upload, started once the
/// caller has let go of its read guard. Detached in the browser, where
/// the answer has gone out; awaited natively, so the tests that follow a
/// link with a remote check see what the browser will have seen a
/// moment later.
pub(crate) async fn push_after_answer(app: crate::router::AppState) {
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    {
        wasm_bindgen_futures::spawn_local(async move {
            // A clone, not a guard: the push is a round trip.
            let tonk = app.read().await.clone();
            if let Err(error) = push_account_main(&tonk).await {
                log!("push behind the login's answer did not land: {error}");
            }
        });
    }
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    {
        let tonk = app.read().await.clone();
        if let Err(error) = push_account_main(&tonk).await {
            log!("push behind the login's answer did not land: {error}");
        }
    }
}

/// Refuse to sync the account's branch by its handle where the reactor would
/// ([`dialog_reactor::BranchReference::may_sync`]), and where the account is
/// one this trial does not take in ([`may_take_account`]).
async fn account_may_sync(tonk: &TonkState) -> Result<(), TonkWorkerError> {
    let profile = tonk.reactor.profile_repository();
    let account = profile.branch(&tonk.active_branch);
    if tonk.sync_queue.is_account_earlier() {
        let session = account.acquire(&tonk.operator).await;
        let session = session.map_err(super::transact::reactor_to_error)?;
        if !super::library::Shipped.converts(&Asked::of(session.handle())) {
            let refusal = dialog_reactor::trial::refusal(dialog_reactor::trial::ASKING);
            return Err(TonkWorkerError::Forbidden(refusal));
        }
    }
    let may = account.may_sync(&tonk.operator).await;
    may.map_err(super::transact::reactor_to_error)
}

async fn sync_ready(tonk: &TonkState, _key: &str, publish: Publish) -> Result<(), String> {
    let session = tonk
        .reactor
        .profile_repository()
        .branch(&tonk.active_branch)
        .acquire(&tonk.operator)
        .await
        .map_err(|error| format!("account branch unavailable: {error}"))?;
    account_may_sync(tonk)
        .await
        .map_err(|error| error.to_string())?;
    // What an earlier release left is moved before this pull, not beside it:
    // a page that opens asks for the move too, and a pull that brings the
    // earlier head to a branch just moved has all of it moved again.
    if let Err(error @ dialog_reactor::ReactorError::Waits { .. }) = move_account(tonk).await {
        return Err(format!("account pull failed: {error}"));
    }
    // Adopt the upstream head and materialize the OPERATIONAL regions.
    //
    // `Download::Everything` walked every block the revision references,
    // history included — and history lives in the same tree as the
    // data, so it dragged the branch's entire lineage down before
    // anything could render. `.operational()` walks only the regions a
    // read can reach: the three data orderings and the blob index.
    //
    // That is every fact the branch holds, so every delegation is local
    // and the authorization walk at the next boot resolves with no
    // network. It replaces proving capabilities one scope at a time,
    // which could only ever cover the scopes it thought to ask for.
    // The download is also ordered BEFORE the head advance, so a failed
    // or offline download leaves the local revision untouched rather
    // than pointing at blocks the store lacks.
    session
        .handle()
        .pull(dialog_repository::Download::Operational)
        .perform(&tonk.operator)
        .await
        .map_err(|error| {
            tonk.sync_queue.hold_account_on(&error);
            format!("account pull failed: {error}")
        })?;
    migrate_adopted_profile_head(tonk).await;
    // The account's own sync is not enough on its own: the operator proves
    // from the PROFILE's access branch, so authority that arrived in the
    // account above is present but unusable until the access branch adopts
    // it. Runs on every sweep, and is a no-op once the upstream is set.
    adopt_account_access(tonk).await;
    // The pull above went through, which is the gate saying this account
    // is served. Recorded on THIS arm too, not only on first hydration:
    // the browser that enrolled already holds the trusted marker, so it
    // takes this path on every sweep and never took the hydrate one. Its
    // "awaiting confirmation" row waited on a fact nothing on that device
    // would ever write, so opening the emailed link left the screen that
    // sent you there unchanged.
    super::customer::record_activation(tonk).await;
    // After the pull, so the seed sees what other devices already recorded,
    // and before the push, so anything it writes leaves with this sweep.
    if seed_sealed_inbox(tonk).await {
        log!("published the account sealed-inbox address in the account space");
    }
    describe_own_device(tonk).await;
    if let Err(error) = converge_account_state(tonk).await {
        log!("account-state convergence after sync failed: {error}");
    }
    let reconciliation = super::repository::reconcile_profile_library(tonk).await;
    let push = match publish {
        // Pushed through the session this function already holds, rather
        // than `push_account_main`, which acquires one of its own for the
        // hydrate arm.
        Publish::Now => session
            .handle()
            .push()
            .perform(&tonk.operator)
            .await
            .map(|_| ())
            .map_err(|error| format!("account push failed: {error}")),
        Publish::Later => Ok(()),
    };
    finish_account_sweep(reconciliation, push)
}

/// Mount and, when necessary, hydrate the configured account repository.
///
/// All remote failures leave the account unhydrated. Only exact remote
/// adoption or a create-if-absent winner writes the trusted marker.
///
/// An already-ready branch is reconciled on the way through, so this doubles as
/// the account repository's catch-up on boot and before an authoritative write.
/// That reconcile is best-effort here; [`ensure_account_state_swept`] is the
/// same work with its outcome reported. This is the form a page waits on, so
/// it answers once the local state is converged and leaves the push to the
/// heartbeat ([`Publish::Later`]).
pub(crate) async fn ensure_account_state(tonk: &TonkState) -> AccountStateStatus {
    let (status, swept) = sweep_account_state(tonk, Publish::Later).await;
    if let Err(error) = swept {
        log!("account repository is ready but did not reconcile: {error}");
    }
    status
}

/// [`ensure_account_state`], plus whether an already-ready branch reconciled.
///
/// The background sweep needs the second half: the account repository is swept
/// here and nowhere else, so a failed pull or push has to reach the caller to
/// become a retryable `sync` instead of being logged and forgotten. `Ok(())`
/// on any path that ran no reconcile — the status carries that story instead.
pub(crate) async fn ensure_account_state_swept(
    tonk: &TonkState,
) -> (AccountStateStatus, Result<(), String>) {
    sweep_account_state(tonk, Publish::Now).await
}

/// The sweep behind both entry points; `publish` says whether it pushes
/// before returning.
async fn sweep_account_state(
    tonk: &TonkState,
    publish: Publish,
) -> (AccountStateStatus, Result<(), String>) {
    // One ensure at a time. The drain heartbeat, the link path, and the
    // save path can all arrive here concurrently, and their futures
    // interleave at await points; dialog's commit takes no per-branch
    // lock, so two interleaved ensures committing profile main or the
    // access branch can tear an artifact — a branch head referencing a
    // blob that never landed, which wedges the worker at the next boot.
    static ENSURE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let _serialized = ENSURE.lock().await;

    // An account with somewhere to sync. A root exists from the moment
    // a passkey does, so the root alone does not mean the account is
    // configured; an address does, and it comes from the customer fact,
    // the resolved DID document, or the link.
    let Ok(root) = super::identity::local_root(tonk).await else {
        return (AccountStateStatus::Unconfigured, Ok(()));
    };
    if !account_configured(tonk).await {
        return (AccountStateStatus::Unconfigured, Ok(()));
    }
    if let Err(error) = super::customer::migrate_customer_record(tonk, &root.root_did).await {
        log!("legacy customer record did not migrate: {error}");
    }

    let key = match configure_account_upstream(tonk, &root.root_did).await {
        Ok(key) => key,
        Err(error) => {
            log!("account upstream configuration failed: {error}");
            return (AccountStateStatus::Unhydrated, Ok(()));
        }
    };

    // An install that mounted the account as a hidden repository keeps
    // that database around until this runs. Once per worker life; the
    // deletion shim never rejects, and everything the repository held
    // is recoverable from the same remote profile main now follows.
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    {
        use std::sync::atomic::{AtomicBool, Ordering};
        static LEGACY_DISCARDED: AtomicBool = AtomicBool::new(false);
        if !LEGACY_DISCARDED.swap(true, Ordering::Relaxed) {
            super::repository::delete_legacy_storage(&key).await;
        }
    }

    // Only an updated tonk can sync this account. What the device already
    // took from it stays in use; say so again, to a page opened since.
    if tonk.sync_queue.is_account_held() {
        super::navigate::notify_outdated(None, true);
        let status = match trusted_marker(tonk).await {
            Ok(marker) if marker_matches(marker.as_deref(), &root.root_did) => {
                AccountStateStatus::Ready
            }
            _ => AccountStateStatus::Unhydrated,
        };
        return (status, Ok(()));
    }

    // Said again to a page opened since. Nothing of the account is here.
    if tonk.sync_queue.is_account_earlier() {
        super::navigate::notify_earlier_account();
        return (AccountStateStatus::Unhydrated, Ok(()));
    }

    match trusted_marker(tonk).await {
        Ok(marker) if marker_matches(marker.as_deref(), &root.root_did) => {
            let swept = sync_ready(tonk, &key, publish).await;
            (AccountStateStatus::Ready, swept)
        }
        Ok(_) => match hydrate_untrusted(tonk).await {
            Ok(()) => match mark_trusted(tonk, &root.root_did).await {
                Ok(()) => {
                    // The path a freshly created account takes, where the
                    // ready sweep above has not run yet.
                    if seed_sealed_inbox(tonk).await {
                        log!("published the account sealed-inbox address in the account space");
                    }
                    describe_own_device(tonk).await;
                    // Hydrating IS activation, observed rather than asked
                    // for: the account remote is attached from enrollment
                    // and the gate refuses an unconfirmed customer, so a
                    // pull that succeeds is the service saying the emailed
                    // link was opened. Recording it here is what replaced
                    // polling a status endpoint — and it works on a device
                    // that never opened the link, since it learns from the
                    // sync it was already doing.
                    super::customer::record_activation(tonk).await;
                    if let Err(error) = converge_account_state(tonk).await {
                        log!("account-state convergence after hydration failed: {error}");
                    }
                    // Push what this sweep just made durable, when this
                    // is the heartbeat's sweep. The marker is written now,
                    // so every later sweep takes the `marker_matches` arm
                    // above, and the heartbeat's pushes there; a sweep a
                    // page is waiting on answers first and leaves the push
                    // to it (see `Publish`).
                    let reconciliation = super::repository::reconcile_profile_library(tonk).await;
                    let pushed = match publish {
                        Publish::Now => push_account_main(tonk).await,
                        Publish::Later => Ok(()),
                    };
                    (
                        AccountStateStatus::Ready,
                        finish_account_sweep(reconciliation, pushed),
                    )
                }
                Err(error) => {
                    log!("account repository hydrated but marker save failed: {error}");
                    (AccountStateStatus::Unhydrated, Ok(()))
                }
            },
            Err(error) => {
                log!("account repository remains unhydrated: {error}");
                (AccountStateStatus::Unhydrated, Ok(()))
            }
        },
        Err(error) => {
            log!("account trusted-base marker unreadable: {error}");
            (AccountStateStatus::Unhydrated, Ok(()))
        }
    }
}

/// Return the account identity only after re-checking the trusted marker.
#[allow(dead_code)]
pub(crate) async fn require_ready_account_state(
    tonk: &TonkState,
) -> Result<ReadyAccountBranch, TonkWorkerError> {
    let root = super::identity::local_root(tonk)
        .await
        .map_err(|_| TonkWorkerError::Conflict("account state is unconfigured".to_string()))?;
    let marker = trusted_marker(tonk).await?;
    if !marker_matches(marker.as_deref(), &root.root_did) {
        return Err(TonkWorkerError::Conflict(
            "account state has no trusted remote base".to_string(),
        ));
    }
    let subject = root.root_did.clone();
    let key = subject.repo_key().to_owned();
    tonk.reactor
        .profile_repository()
        .branch(&tonk.active_branch)
        .acquire(&tonk.operator)
        .await
        .map_err(|error| TonkWorkerError::Internal(error.to_string()))?;
    Ok(ReadyAccountBranch { key, subject })
}

/// The passkeys that can recover this account, newest first.
///
/// Found through the envelopes rather than by a field: each passkey's row is
/// keyed on the custody DID its PRF output derives, which is the `to` of the
/// `secret:message` this account sealed to it. So the account is reached by
/// the message's `sender`, and no row carries a second copy of it.
async fn read_passkeys(
    tonk: &TonkState,
    ready: &ReadyAccountBranch,
) -> Result<Vec<tonk_schema::RecoveryPasskey>, TonkWorkerError> {
    use dialog_query::{Output as _, Query, Term};

    let branch = tonk
        .reactor
        .profile_repository()
        .branch(&tonk.active_branch)
        .acquire(&tonk.operator)
        .await
        .map_err(|error| TonkWorkerError::Internal(format!("open ready account state: {error}")))?;

    // `from` is optional on the concept, so it binds as a variable and the
    // sender is matched here.
    let envelopes: Vec<SecretMessage> = branch
        .handle()
        .query()
        .select(Query::<SecretMessage> {
            this: Term::var("this"),
            to: Term::var("to"),
            message: Term::var("message"),
            from: Term::var("from"),
        })
        .perform(&tonk.operator)
        .try_vec()
        .await
        .map_err(|error| {
            TonkWorkerError::Internal(format!("read the account envelopes: {error:?}"))
        })?;

    let mut passkeys = Vec::new();
    for envelope in envelopes {
        if envelope
            .from
            .as_ref()
            .is_none_or(|sender| sender.0 != ready.subject.this())
        {
            continue;
        }
        let rows: Vec<tonk_schema::RecoveryPasskey> = branch
            .handle()
            .query()
            .select(Query::<tonk_schema::RecoveryPasskey> {
                this: Term::from(envelope.to.0.clone()),
                credential_id: Term::var("credential_id"),
                created_at: Term::var("created_at"),
                created_on: Term::var("created_on"),
                name: Term::var("name"),
                display_name: Term::var("display_name"),
            })
            .perform(&tonk.operator)
            .try_vec()
            .await
            .map_err(|error| {
                TonkWorkerError::Internal(format!("read the passkey facts: {error:?}"))
            })?;
        passkeys.extend(rows);
    }
    passkeys.sort_by_key(|passkey| std::cmp::Reverse(passkey.seconds()));
    Ok(passkeys)
}

/// When this account's recovery phrase was set up, or `None` when it has
/// none. Joined the way [`read_passkeys`] joins: the account's envelopes
/// by sender, then the phrase row on each envelope's custody DID.
///
/// A phrase cannot be revoked, so this is the whole of why a second one
/// is refused: the first would keep working beside it.
pub(crate) async fn recovery_phrase(tonk: &TonkState) -> Result<Option<u64>, TonkWorkerError> {
    use dialog_query::{Output as _, Query, Term};

    let subject = super::identity::local_root(tonk)
        .await
        .map_err(|error| TonkWorkerError::NotFound(format!("no account is signed in: {error}")))?
        .root_did;
    let branch = tonk
        .reactor
        .profile_repository()
        .branch(&tonk.active_branch)
        .acquire(&tonk.operator)
        .await
        .map_err(|error| TonkWorkerError::Internal(format!("open account state: {error}")))?;
    let envelopes: Vec<SecretMessage> = branch
        .handle()
        .query()
        .select(Query::<SecretMessage> {
            this: Term::var("this"),
            to: Term::var("to"),
            message: Term::var("message"),
            from: Term::var("from"),
        })
        .perform(&tonk.operator)
        .try_vec()
        .await
        .map_err(|error| {
            TonkWorkerError::Internal(format!("read the account envelopes: {error:?}"))
        })?;
    for envelope in envelopes {
        if envelope
            .from
            .as_ref()
            .is_none_or(|sender| sender.0 != subject.this())
        {
            continue;
        }
        let rows: Vec<tonk_schema::RecoveryPhrase> = branch
            .handle()
            .query()
            .select(Query::<tonk_schema::RecoveryPhrase> {
                this: Term::from(envelope.to.0.clone()),
                created_at: Term::var("created_at"),
            })
            .perform(&tonk.operator)
            .try_vec()
            .await
            .map_err(|error| {
                TonkWorkerError::Internal(format!("read the recovery phrase: {error:?}"))
            })?;
        if let Some(row) = rows.into_iter().next() {
            return Ok(Some(row.created_at.0));
        }
    }
    Ok(None)
}

/// The most recently created passkey's metadata, for the account panel.
///
/// Best-effort by design — the dashboard has an explicit unavailable state and
/// must not fail because a hidden system repository is mid-hydration. Every
/// `None` that is not simply "no fact" is logged, so an unreadable branch is
/// visible rather than silent.
pub(crate) async fn passkey_facts(tonk: &TonkState) -> Option<tonk_worker_api::PasskeyMetadata> {
    // No readiness gate: these are display facts the enrolling device
    // itself wrote on profile main, so they are answerable the moment
    // the account exists — which is exactly the window the dashboard
    // first renders in. The gate guards authoritative edits, and a
    // summary read is not one.
    let subject = super::identity::local_root(tonk).await.ok()?.root_did;
    let key = subject.repo_key().to_owned();
    let branch = ReadyAccountBranch { key, subject };
    match read_passkeys(tonk, &branch).await {
        Ok(passkeys) => {
            passkeys
                .into_iter()
                .next()
                .map(|passkey| tonk_worker_api::PasskeyMetadata {
                    created_at: passkey.seconds(),
                    created_on: passkey.created_on.0,
                })
        }
        Err(error) => {
            log!("account passkey facts unreadable: {error}");
            None
        }
    }
}

/// Point this profile's access branch at the account and pull it.
///
/// The account repository syncing with its own remote is not enough: the
/// operator resolves proofs from the PROFILE's access branch, so authority
/// living in the account is present but unusable until the access branch
/// adopts it. This is what makes a recovered delegation authorize anything.
///
/// The access branch is the branch the profile is on, the one the session
/// operator was built for: each account's branch carries that account's
/// authority, and adopting through a fixed branch would pull one account
/// with another's grants.
///
/// Best-effort and non-fatal, like the rest of the sweep: a device that
/// cannot reach the account keeps whatever authority it already holds.
/// Returns whether it adopted, and logs every reason it did not.
pub(crate) async fn adopt_account_access(tonk: &TonkState) -> bool {
    if let Err(error) = account_may_sync(tonk).await {
        log!("the account is not adopted: {error}");
        return false;
    }
    let Ok(root) = super::identity::local_root(tonk).await else {
        return false;
    };
    let subject = root.root_did.clone();
    let repository = Repository::from(tonk.profile.did());
    let access = match repository
        .branch(tonk.active_branch.as_str())
        .open()
        .perform(&tonk.operator)
        .await
    {
        Ok(branch) => branch,
        Err(error) => {
            log!("open profile access branch to adopt the account: {error}");
            return false;
        }
    };

    // A remote resolved against the ACCOUNT's DID. A local upstream would
    // resolve against this profile's own subject and could only name a
    // sibling branch, never the account's.
    let Ok(remote) = account_remote(tonk).await else {
        log!("the worker origin is unavailable, so the account has no remote");
        return false;
    };
    let address = SiteAddress::from(UcanAddress::new(remote.as_str()));
    let remote = match tonk_account::peer::connect(address, subject, &tonk.operator).await {
        Ok(remote) => remote,
        Err(error) => {
            log!("configure the account access remote: {error}");
            return false;
        }
    };
    let upstream = match remote
        .branch(dialog_repository::ACCESS_BRANCH)
        .open()
        .perform(&tonk.operator)
        .await
    {
        Ok(branch) => branch,
        Err(error) => {
            log!("open the account access branch: {error}");
            return false;
        }
    };

    match tonk_account::delegations::adopt_account_upstream(&access, upstream, &tonk.operator).await
    {
        Ok(_) => true,
        Err(error) => {
            log!("adopt the account as the access upstream: {error}");
            false
        }
    }
}

/// Retain a `space → account-root` delegation into this device's account
/// space, resolving the branch and swallowing every failure.
///
/// The retain itself is [`tonk_account::delegations::retain_space_delegation`],
/// shared with the CLI so both adapters retain the same thing. What is local
/// to the worker is how the branch is reached (through the reactor, so the
/// write joins the sync queue) and the decision to treat failure as
/// non-fatal: a space is fully usable the moment its delegation reaches the
/// profile's own access branch, so failing space creation because a hidden
/// system repository was mid-hydration would trade a working space for a
/// recoverable one. Returns whether it retained, and logs every reason it did
/// not.
pub(crate) async fn retain_space_delegation(tonk: &TonkState, chain: &DelegationChain) -> bool {
    let ready = match require_ready_account_state(tonk).await {
        Ok(ready) => ready,
        // Unconfigured and unhydrated are ordinary states for a signed-out or
        // still-hydrating profile, not failures worth a line in the log.
        Err(_) => return false,
    };
    let branch = match tonk
        .reactor
        .profile_repository()
        .branch(&tonk.active_branch)
        .acquire(&tonk.operator)
        .await
    {
        Ok(branch) => branch,
        Err(error) => {
            log!("open account branch to retain space delegation: {error}");
            return false;
        }
    };
    match tonk_account::delegations::retain_space_delegation(branch.handle(), chain, &tonk.operator)
        .await
    {
        Ok(wrote) => {
            #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
            if wrote {
                tonk.sync_queue.mark_dirty(&ready.key, js_sys::Date::now());
            }
            // The routing key only feeds the wasm dirty-marking above.
            #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
            let _ = &ready;
            wrote
        }
        Err(error) => {
            log!("retain space delegation into account space: {error}");
            false
        }
    }
}

/// Describe this device's own link in the account space, best-effort.
///
/// Runs on every sweep like the passkey-fact seed: retaining is
/// content-addressed, so an already-described device commits nothing.
/// This is what puts the signing browser's own row where every device's
/// list reads — sign-up, passkey sign-in, and accounts that predate the
/// facts all converge through it.
pub(crate) async fn describe_own_device(tonk: &TonkState) {
    // No root is an ordinary state for a signed-out profile, reached on
    // every sweep; not worth a line in the log.
    let Ok(root) = super::identity::local_root(tonk).await else {
        return;
    };
    if let Err(error) = crate::onboarding::describe_device_link(
        tonk,
        &root.delegation,
        crate::onboarding::device_title(),
    )
    .await
    {
        log!("describe this device's link: {error}");
    }
}

/// The account's published encryption key, when the account is ready and
/// has one.
pub(crate) async fn read_sealed_inbox(
    tonk: &TonkState,
    ready: &ReadyAccountBranch,
) -> Result<Option<dialog_varsig::Did>, TonkWorkerError> {
    published_sealed_inbox(tonk, &ready.subject).await
}

/// The encryption key published for `account` on profile `main`, if any.
/// Reads the branch as it is, ready or not: the fact arrives with the
/// account pull or is written locally, and neither needs the descriptor
/// gate to be read back.
pub(crate) async fn published_sealed_inbox(
    tonk: &TonkState,
    account: &dialog_varsig::Did,
) -> Result<Option<dialog_varsig::Did>, TonkWorkerError> {
    let branch = tonk
        .reactor
        .profile_repository()
        .branch(&tonk.active_branch)
        .acquire(&tonk.operator)
        .await
        .map_err(|error| TonkWorkerError::Internal(format!("open profile main: {error}")))?;
    let rows: Vec<AccountSealedInbox> = branch
        .handle()
        .query()
        .select(Query::<AccountSealedInbox> {
            this: Term::from(account.this()),
            address: Term::var("address"),
        })
        .perform(&tonk.operator)
        .try_vec()
        .await
        .map_err(|error| {
            TonkWorkerError::Internal(format!("read account sealed-inbox address: {error:?}"))
        })?;
    rows.into_iter()
        .next()
        .map(|row| {
            row.address.0.to_string().parse().map_err(|error| {
                TonkWorkerError::Internal(format!(
                    "the published sealed-inbox address is not a DID: {error}"
                ))
            })
        })
        .transpose()
}

/// Publish the recipient the root record carries as the account's
/// encryption key, when the account space does not already say so.
/// Returns whether it wrote.
///
/// Only a ceremony that held the secret records a recipient, so a
/// device that merely links has nothing to contribute and returns
/// `false`. A differing published key is replaced: the record comes
/// from the most recent ceremony, and rotation is what changes it.
pub(crate) async fn seed_sealed_inbox(tonk: &TonkState) -> bool {
    let Ok(ready) = require_ready_account_state(tonk).await else {
        return false;
    };
    let Ok(root) = super::identity::local_root(tonk).await else {
        return false;
    };
    let Some(recipient) = root.encryption_key else {
        return false;
    };
    match read_sealed_inbox(tonk, &ready).await {
        Ok(Some(published)) if published == recipient => return false,
        Ok(_) => {}
        Err(error) => {
            log!("account encryption key unreadable before seeding: {error}");
            return false;
        }
    }
    if let Err(error) = tonk
        .reactor
        .profile_repository()
        .branch(&tonk.active_branch)
        .transaction()
        .assert(AccountSealedInbox::new(
            ready.subject.this(),
            recipient.this(),
        ))
        .commit()
        .perform(&tonk.operator)
        .await
    {
        log!("commit account encryption key: {error}");
        return false;
    }
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    tonk.sync_queue.mark_dirty(&ready.key, js_sys::Date::now());
    true
}

/// Take the principal `seed` is the key of (`subject`, a space or an open
/// invite's principal) into the custody of the account the profile acts
/// for: its key held sealed to the account, a copy kept for this profile,
/// and its authority delegated on to the account (an invite's with the
/// chain proving it). This is the custody tonk and dialog share; the
/// account's other devices recover the principal from it. Returns whether
/// it took custody.
///
/// Best-effort, like [`retain_space_delegation`]: the subject is usable
/// the moment its signer exists locally, so a failure is logged rather than
/// failing the caller.
pub(crate) async fn custody_seed(
    tonk: &TonkState,
    subject: &dialog_varsig::Did,
    kind: SeedKind,
    seed: Zeroizing<[u8; 32]>,
) -> bool {
    use dialog_credentials::key::ExtractableKey as _;
    use dialog_varsig::Principal as _;

    let key =
        match <dialog_credentials::Ed25519Signer<dialog_credentials::Extractable>>::import(&*seed)
            .await
        {
            Ok(key) => key,
            Err(error) => {
                log!("seed for {subject} not custodied: {error:?}");
                return false;
            }
        };
    if key.did() != *subject {
        log!("seed for {subject} not custodied: it derives {}", key.did());
        return false;
    }
    if let Err(error) = tonk.profile.adopt_principal(kind.held(), key).await {
        log!("seed for {subject} not custodied: {error}");
        return false;
    }
    // Custody lands on profile main, which syncs with the account: nudge it
    // out rather than waiting for the next sweep.
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    if let Ok(ready) = require_ready_account_state(tonk).await {
        tonk.sync_queue.mark_dirty(&ready.key, js_sys::Date::now());
    }
    true
}

/// Reconcile account-derived state into this device's local spaces.
///
/// The idempotent catch-up runs after every successful account pull. It
/// projects the authoritative account display name, applies the latest
/// directory mount facts to replicas already present on this device, repairs
/// names learned after a joined space hydrated, and attaches the account
/// provider to genuinely local-only spaces once the customer is served.
/// Every space is checked independently; a failure is logged and left for the
/// next sweep rather than failing its siblings.
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
pub(crate) async fn converge_account_state(tonk: &TonkState) -> Result<(), TonkWorkerError> {
    use tonk_schema::{AccountDisplayName, ProfileName};

    let ready = require_ready_account_state(tonk).await?;
    let account = tonk
        .reactor
        .profile_repository()
        .branch(&tonk.active_branch)
        .acquire(&tonk.operator)
        .await
        .map_err(|error| TonkWorkerError::Internal(format!("open ready account state: {error}")))?;
    let names: Vec<AccountDisplayName> = account
        .handle()
        .query()
        .select(Query::<AccountDisplayName> {
            this: Term::from(ready.subject.this()),
            name: Term::var("name"),
        })
        .perform(&tonk.operator)
        .try_vec()
        .await
        .map_err(|error| {
            TonkWorkerError::Internal(format!("read account display name: {error:?}"))
        })?;
    if let Some(name) = names.into_iter().next().map(|name| name.name.0) {
        let profile_entity = tonk.profile.did().this();
        let profile = tonk
            .reactor
            .profile_repository()
            .branch(&tonk.active_branch)
            .acquire(&tonk.operator)
            .await
            .map_err(|error| {
                TonkWorkerError::Internal(format!("open profile name cache: {error}"))
            })?;
        let cached: Vec<ProfileName> = profile
            .handle()
            .query()
            .select(Query::<ProfileName> {
                this: Term::from(profile_entity.clone()),
                name: Term::var("name"),
            })
            .perform(&tonk.operator)
            .try_vec()
            .await
            .map_err(|error| TonkWorkerError::Internal(format!("read profile name: {error:?}")))?;
        let profile_changed = cached.first().is_none_or(|cached| cached.name.0 != name);
        if profile_changed {
            tonk.reactor
                .profile_repository()
                .branch(&tonk.active_branch)
                .transaction()
                .assert(ProfileName::new(profile_entity, name.clone()))
                .commit()
                .perform(&tonk.operator)
                .await
                .map_err(|error| {
                    TonkWorkerError::Internal(format!("project account name to profile: {error}"))
                })?;
        }

        project_member_names(tonk, &ready.subject, &name, profile_changed).await;
    }

    if let Err(error) = recover_created_spaces(tonk, &ready).await {
        log!("recover agent-created spaces: {error}");
    }
    super::adopt::reconcile_account_spaces(tonk).await;
    Ok(())
}

/// Import immutable custody receipts through the currently linked account.
#[cfg(any(test, all(target_arch = "wasm32", target_os = "unknown")))]
pub(super) async fn recover_created_spaces(
    tonk: &TonkState,
    ready: &ReadyAccountBranch,
) -> anyhow::Result<()> {
    use dialog_ucan::UcanDelegation;
    use tonk_identity::created_space::{Handoff, LIST};
    let Some(link) = super::account::account_link(tonk).await else {
        return Ok(());
    };
    anyhow::ensure!(link.issuer() == &ready.subject, "account link changed");
    let remote: url::Url = account_remote(tonk).await?.parse()?;
    let request = tonk_identity::request::build_device_invocation(
        tonk.profile.credential().signer().clone(),
        &link,
        LIST.map(str::to_string).to_vec(),
        Default::default(),
    )
    .await?;
    let response = super::http::post_cbor(&remote, &request).await?;
    let receipts: Vec<String> = serde_json::from_slice(&response.body)?;
    for receipt in receipts {
        let bytes = hex::decode(receipt)?;
        let grant = DelegationChain::try_from(bytes.as_slice())?;
        let subject = grant.issuer().clone();
        if dialog_repository::secrets::held_principal(tonk.profile.state(), &subject, &tonk.profile)
            .await?
            .is_some_and(|key| key.to == ready.subject)
        {
            continue;
        }
        let handoff = Handoff::read(grant, &ready.subject).await?;
        let home = tonk_invite::home_address(&handoff.owner_grant)?
            .ok_or_else(|| anyhow::anyhow!("space has no home"))?;
        anyhow::ensure!(home == remote, "space handoff names a different home");
        tonk.profile
            .access()
            .save(UcanDelegation(handoff.owner_grant.clone()))
            .perform(&tonk.operator)
            .await?;
        let main = tonk
            .reactor
            .profile_repository()
            .branch(&tonk.active_branch)
            .acquire(&tonk.operator)
            .await?;
        // The signed owner grant also serves as the imported marker shared
        // across devices. A later import must not restore revoked leaves.
        let imported = main
            .handle()
            .delegations()
            .issued_to(ready.subject.clone())
            .perform(&tonk.operator)
            .await?
            .iter()
            .any(|held| held.0.proof_cids() == handoff.owner_grant.proof_cids());
        if !imported {
            for leaf in &handoff.grants {
                tonk_account::delegations::retain_space_delegation(
                    main.handle(),
                    leaf,
                    &tonk.operator,
                )
                .await?;
            }
            let configuration = super::repository::space_config(home.as_str())?;
            super::repository::record_created_space_mount(
                tonk,
                &subject,
                &configuration,
                Some(&handoff.name),
            )
            .await?;
        }
        let mounted = super::adopt::ensure_space_mounted(tonk, subject.as_str()).await?;
        // An already-imported receipt can outlive its directory listing.
        anyhow::ensure!(mounted || imported, "created space has no local mount");
        if tonk_account::delegations::retain_space_delegation(
            main.handle(),
            &handoff.owner_grant,
            &tonk.operator,
        )
        .await?
        {
            tonk.sync_queue
                .mark_dirty(&ready.key, super::sync::now_millis());
        }
        dialog_repository::secrets::hold_principal(
            tonk.profile.state(),
            &subject,
            SeedKind::Space.held(),
            dialog_repository::secrets::sealed_message(&ready.subject, handoff.sealed),
            &tonk.profile,
        )
        .await?;
    }
    Ok(())
}

/// Project `name` onto `member`'s row in every known real space's roster,
/// queueing each space that changed for sync. `republish` also refreshes
/// the self-identity overlay of the spaces that did not change, for a
/// profile-name cache that did.
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
async fn project_member_names(
    tonk: &TonkState,
    member: &dialog_varsig::Did,
    name: &str,
    republish: bool,
) {
    for key in crate::router::profile_name::real_space_keys(tonk).await {
        let changed = match crate::router::profile_name::project_member_name(
            tonk, &key, member, name,
        )
        .await
        {
            Ok(changed) => {
                if changed {
                    tonk.sync_queue.mark_dirty(&key, js_sys::Date::now());
                }
                changed
            }
            Err(error) => {
                log!("member name projection for '{key}' failed: {error}");
                false
            }
        };
        if changed || republish {
            crate::router::sync::publish_self_identity(tonk, &key, tonk_account::MAIN_BRANCH).await;
        }
    }
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
pub(crate) async fn converge_account_state(_tonk: &TonkState) -> Result<(), TonkWorkerError> {
    Ok(())
}

fn account_state_unavailable() -> TonkWorkerError {
    TonkWorkerError::AccountStateUnavailable(
        "Finish or retry account setup at /account before changing the linked account name"
            .to_string(),
    )
}

async fn adopt_account_display_name(
    tonk: &TonkState,
    name: &str,
) -> Result<tonk_worker_api::AccountDisplayNameResponse, TonkWorkerError> {
    use tonk_schema::{AccountDisplayName, prelude::DidExt as _};

    let ready = require_ready_account_state(tonk)
        .await
        .map_err(|_| account_state_unavailable())?;
    tonk.reactor
        .profile_repository()
        .branch(&tonk.active_branch)
        .transaction()
        .assert(AccountDisplayName::new(
            ready.subject.this(),
            name.to_string(),
        ))
        .commit()
        .perform(&tonk.operator)
        .await
        .map_err(|error| {
            TonkWorkerError::Internal(format!("commit account display name: {error}"))
        })?;
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    tonk.sync_queue.mark_dirty(&ready.key, js_sys::Date::now());
    // The rename's own fan-out: every space this device can reach gets
    // the name now and is queued for sync; the sweep catches up the rest.
    converge_account_state(tonk).await?;
    Ok(tonk_worker_api::AccountDisplayNameResponse {
        name: name.to_string(),
    })
}

/// Seed the authoritative name from this device's current profile name when
/// the account repository is ready and still unnamed.
pub(crate) async fn initialize_display_name(
    tonk: &TonkState,
) -> Result<tonk_worker_api::AccountDisplayNameResponse, TonkWorkerError> {
    use tonk_schema::{AccountDisplayName, prelude::DidExt as _};

    if ensure_account_state(tonk).await != AccountStateStatus::Ready {
        return Err(account_state_unavailable());
    }
    let ready = require_ready_account_state(tonk)
        .await
        .map_err(|_| account_state_unavailable())?;
    let branch = tonk
        .reactor
        .profile_repository()
        .branch(&tonk.active_branch)
        .acquire(&tonk.operator)
        .await
        .map_err(|error| TonkWorkerError::Internal(format!("open ready account state: {error}")))?;
    let existing: Vec<AccountDisplayName> = branch
        .handle()
        .query()
        .select(Query::<AccountDisplayName> {
            this: Term::from(ready.subject.this()),
            name: Term::var("name"),
        })
        .perform(&tonk.operator)
        .try_vec()
        .await
        .map_err(|error| {
            TonkWorkerError::Internal(format!("read initial account display name: {error:?}"))
        })?;
    if let Some(existing) = existing.into_iter().next() {
        converge_account_state(tonk).await?;
        return Ok(tonk_worker_api::AccountDisplayNameResponse {
            name: existing.name.0,
        });
    }

    let name = crate::router::profile_name::resolve_display_name(tonk).await;
    adopt_account_display_name(tonk, &name).await
}

/// Apply the display-name flow used by both the result-bearing HTTP endpoint
/// and the legacy transient command handler.
pub(crate) async fn rename_display_name(
    tonk: &TonkState,
    name: &str,
) -> Result<Option<tonk_worker_api::AccountDisplayNameResponse>, TonkWorkerError> {
    use tonk_schema::{ProfileName, prelude::DidExt as _};
    use tonk_worker_api::AccountDisplayNameResponse;

    let name = name.trim();
    if name.is_empty() {
        return Ok(None);
    }

    if super::account::provider(tonk).await.is_some() {
        if ensure_account_state(tonk).await != AccountStateStatus::Ready {
            return Err(account_state_unavailable());
        }
        let response = adopt_account_display_name(tonk, name).await?;
        // Roster upkeep: the switcher row shows the new name.
        super::profiles::upsert_active_entry(tonk, None).await;
        return Ok(Some(response));
    }

    let profile_entity = tonk.profile.did().this();
    tonk.reactor
        .profile_repository()
        .branch(&tonk.active_branch)
        .transaction()
        .assert(ProfileName::new(profile_entity, name.to_string()))
        .commit()
        .perform(&tonk.operator)
        .await
        .map_err(|error| {
            TonkWorkerError::Internal(format!("failed to persist profile name override: {error}"))
        })?;

    // Keyed the way the membership rows were written: on the persisted
    // root when there is one, else on the device.
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    {
        let member = super::account::member_did(tonk).await?;
        project_member_names(tonk, &member, name, true).await;
    }

    // Roster upkeep: the switcher row shows the new name.
    super::profiles::upsert_active_entry(tonk, None).await;

    Ok(Some(AccountDisplayNameResponse {
        name: name.to_string(),
    }))
}

#[cfg(test)]
pub(crate) mod tests {

    /// Linking records the account as a branch and makes it active.
    //
    // Wasm-only: `router::tests::test_state` builds a worker state the
    // native target does not compile.
    ///
    /// The replica row this writes alongside is what the sync drain
    /// routes by; this is the same link as the DATA model describes it,
    /// so a view can read which account is current without asking the
    /// worker.
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    #[dialog_common::test]
    async fn it_records_the_account_as_the_active_branch() {
        use dialog_credentials::Ed25519Signer;
        use dialog_varsig::Principal as _;

        let state = crate::router::tests::test_state().await;
        let account = Ed25519Signer::import(&[94; 32]).await.unwrap().did();

        super::record_account_branch(&state, &account, &probe_address()).await;

        let resolved = crate::router::profile::active_account(&state)
            .await
            .expect("an account");
        assert_eq!(
            resolved,
            account.this(),
            "linking makes the account's branch the active one",
        );
    }

    /// A link pass that started before the profile left the account does
    /// not bring it back.
    ///
    /// The account catch-up runs detached and holds the state it started
    /// with, so it can reach this write after a sign-out, or an added
    /// account, already moved the profile to a branch that follows
    /// nothing. Re-asserting its own branch as the active one there
    /// undoes the move: the next page reads the account's branch off
    /// `meta` and renders signed in. Only a profile with no active
    /// branch on record takes one from a link.
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    #[dialog_common::test]
    async fn it_leaves_the_active_branch_where_the_profile_moved_it() {
        use dialog_credentials::Ed25519Signer;
        use dialog_varsig::Principal as _;

        let state = crate::router::tests::test_state().await;
        let account = Ed25519Signer::import(&[98; 32]).await.unwrap().did();
        super::record_account_branch(&state, &account, &probe_address()).await;

        crate::router::profile::leave_account(&state).await;
        let landed =
            crate::router::profile::active_branch_name(&state.reactor, &state.operator).await;
        assert_ne!(
            landed.as_deref(),
            Some(state.active_branch.as_str()),
            "leaving moves the profile off the account's branch",
        );

        // The pass that was still running when the profile left.
        super::record_account_branch(&state, &account, &probe_address()).await;

        assert_eq!(
            crate::router::profile::active_branch_name(&state.reactor, &state.operator).await,
            landed,
            "a late link pass leaves the active branch where the profile moved it",
        );
        assert_eq!(
            crate::router::profile::active_account(&state).await,
            None,
            "the profile stays signed out",
        );
    }

    /// An address a test can recognize when it reads it back.
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    fn probe_address() -> dialog_repository::SiteAddress {
        dialog_repository::SiteAddress::from(UcanAddress::new("https://probe.example/sync"))
    }

    /// Linking records where the serving peer is reachable, keyed by
    /// the `did:web` its endpoint names.
    ///
    /// The address is what turns "which peer" into a peer something can
    /// dial, so the branch rows are only half a link without it. Keyed
    /// on the SERVICE rather than the account: the query below asks for
    /// `did:web:probe.example` without ever naming the account, which
    /// is what makes a second account on the same service share the row
    /// instead of writing another.
    ///
    /// Read back through `decode` rather than compared as bytes — what
    /// has to survive the round trip is the `SiteAddress`.
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    #[dialog_common::test]
    async fn it_records_where_the_serving_peer_is_reachable() {
        use dialog_query::{Query, Term};
        use dialog_varsig::Principal as _;
        use tonk_schema::PeerAddress;

        let state = crate::router::tests::test_state().await;
        let account = Ed25519Signer::import(&[95; 32]).await.unwrap().did();

        super::record_account_branch(&state, &account, &probe_address()).await;

        let peer: dialog_corpus::Entity = "did:web:probe.example"
            .parse()
            .expect("the derived peer DID is an entity");
        let session = state
            .reactor
            .profile_repository()
            .branch(crate::router::repository::META_BRANCH)
            .acquire(&state.operator)
            .await
            .expect("the meta branch");
        let rows: Vec<PeerAddress> = session
            .handle()
            .query()
            .select(Query::<PeerAddress> {
                this: Term::from(peer),
                address: Term::var("address"),
            })
            .perform(&state.operator)
            .try_vec()
            .await
            .expect("the query runs");

        let recorded = rows.first().expect("the serving peer has an address");
        assert_eq!(
            recorded.address.decode().expect("the address decodes"),
            probe_address(),
            "the address a link was made through is the one recorded for the peer",
        );
    }

    /// Two accounts on one service share that service's address row.
    ///
    /// The reason to derive the peer from the endpoint rather than key
    /// on the account: a changed service address is then one update,
    /// not one per account linked through it.
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    #[dialog_common::test]
    async fn it_keeps_one_address_for_a_service_serving_two_accounts() {
        use dialog_query::{Query, Term};
        use dialog_varsig::Principal as _;
        use tonk_schema::PeerAddress;

        let state = crate::router::tests::test_state().await;
        let first = Ed25519Signer::import(&[96; 32]).await.unwrap().did();
        let second = Ed25519Signer::import(&[97; 32]).await.unwrap().did();

        super::record_account_branch(&state, &first, &probe_address()).await;
        super::record_account_branch(&state, &second, &probe_address()).await;

        let session = state
            .reactor
            .profile_repository()
            .branch(crate::router::repository::META_BRANCH)
            .acquire(&state.operator)
            .await
            .expect("the meta branch");
        let rows: Vec<PeerAddress> = session
            .handle()
            .query()
            .select(Query::<PeerAddress> {
                this: Term::from(
                    "did:web:probe.example"
                        .parse::<dialog_corpus::Entity>()
                        .expect("the derived peer DID is an entity"),
                ),
                address: Term::var("address"),
            })
            .perform(&state.operator)
            .try_vec()
            .await
            .expect("the query runs");

        assert_eq!(
            rows.len(),
            1,
            "one service is one peer however many accounts it serves",
        );
        assert_eq!(
            rows[0].address.decode().expect("the address decodes"),
            probe_address(),
        );
    }
    use dialog_credentials::Ed25519Signer;
    #[cfg(target_arch = "wasm32")]
    use wasm_bindgen_test::wasm_bindgen_test_configure;
    #[cfg(target_arch = "wasm32")]
    wasm_bindgen_test_configure!(run_in_service_worker);

    #[cfg(not(target_arch = "wasm32"))]
    use dialog_common::helpers::Provisionable as _;

    use super::*;
    use dialog_varsig::Principal;

    /// The marker answers "did I trust a base for THIS account", so a
    /// marker naming another account — or none at all — is not ready.
    #[dialog_common::test]
    async fn it_requires_the_marker_to_name_this_account() {
        use dialog_varsig::Principal as _;

        let root = Ed25519Signer::import(&[7; 32]).await.unwrap();
        let subject = root.did();
        let other = Ed25519Signer::import(&[9; 32]).await.unwrap().did();

        assert!(marker_matches(Some(subject.as_str().as_bytes()), &subject));
        assert!(!marker_matches(None, &subject));
        assert!(!marker_matches(Some(other.as_str().as_bytes()), &subject));
    }

    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    #[dialog_common::test]
    async fn it_projects_the_name_to_each_space_and_catches_up_the_ones_it_could_not_reach() {
        use dialog_varsig::Principal as _;
        use tonk_schema::prelude::DidExt as _;

        let state = crate::router::tests::test_state().await;
        // This test is about PROJECTING a name into each space, so it
        // needs one to exist. Nothing writes a name at bootstrap any
        // more (a derived placeholder was indistinguishable from a name
        // the person chose), so the test stamps its own.
        {
            use tonk_schema::prelude::DidExt as _;
            let profile_entity = state.profile.did().this();
            state
                .reactor
                .profile_repository()
                .branch(&state.active_branch)
                .transaction()
                .assert(tonk_schema::ProfileName::new(
                    profile_entity,
                    tonk_schema::petname(&state.profile.did()),
                ))
                .commit()
                .perform(&state.operator)
                .await
                .unwrap();
        }
        let (app, state, _lsp) = crate::router::api_router_with_state(state);
        let key_a = crate::router::tests::put_repo(&app, "account-project-a").await;
        let key_c = crate::router::tests::put_repo(&app, "account-project-c").await;

        // The descriptor must be signed by the root `test_state` persisted:
        // linking now attaches a provider to that exact local root.
        let seed = {
            let tonk = state.read().await;
            crate::router::tests::test_root_seed(&tonk.profile_name)
        };
        let root = Ed25519Signer::import(&seed).await.unwrap();
        let missing = Ed25519Signer::import(&[77; 32]).await.unwrap().did();
        let missing_key = missing.repo_key().to_owned();
        {
            let tonk = state.read().await;
            let matching = crate::router::account::tests_matching_request(&tonk).await;
            crate::router::account::persist_link(&tonk, &matching)
                .await
                .unwrap();
            tonk.profile
                .secrets()
                .site(
                    crate::credential::branch_site(
                        tonk_account::TRUSTED_BASE_CREDENTIAL_SITE,
                        &tonk.active_branch,
                    )
                    .as_str(),
                )
                .save(root.did().as_str().as_bytes().to_vec())
                .perform(&tonk.profile)
                .await
                .unwrap();
            tonk.reactor
                .profile_repository()
                .branch(&tonk.active_branch)
                .transaction()
                .assert(Replica::new(tonk.profile.did(), missing.clone()))
                .commit()
                .perform(&tonk.operator)
                .await
                .unwrap();
            tonk.reactor.run_scheduled_polls(&tonk.operator).await;
            assert_eq!(ensure_account_state(&tonk).await, AccountStateStatus::Ready);

            let response = rename_display_name(&tonk, "shared-name")
                .await
                .unwrap()
                .unwrap();
            assert_eq!(response.name, "shared-name");
        }
        // The rename projected to the spaces it could reach, and the one
        // it could not is left for the sweep rather than failing the rest.
        let member_name = |names: Vec<tonk_schema::MemberName>| {
            names
                .into_iter()
                .map(|row| row.name.0)
                .find(|name| name == "shared-name")
        };
        for key in [&key_a, &key_c] {
            assert_eq!(
                member_name(crate::router::tests::content_member_names(&state, key).await)
                    .as_deref(),
                Some("shared-name"),
                "the rename projects to a mounted space"
            );
        }

        let (before_a, before_c) = {
            let tonk = state.read().await;
            let a = tonk
                .reactor
                .repository(&key_a)
                .branch(tonk_account::MAIN_BRANCH)
                .acquire(&tonk.operator)
                .await
                .unwrap()
                .handle()
                .revision();
            let c = tonk
                .reactor
                .repository(&key_c)
                .branch(tonk_account::MAIN_BRANCH)
                .acquire(&tonk.operator)
                .await
                .unwrap()
                .handle()
                .revision();
            (a, c)
        };

        {
            let tonk = state.read().await;
            let credential = tonk_account::peer::mount_verifier(
                tonk.profile.storage(),
                crate::device::space_location(&missing_key),
                &missing,
            )
            .await
            .unwrap();
            let repository = Repository::from(credential);
            repository
                .branch(tonk_account::MAIN_BRANCH)
                .open()
                .perform(&tonk.operator)
                .await
                .unwrap();

            // The sweep's catch-up reaches the space the rename could not.
            converge_account_state(&tonk).await.unwrap();
            let caught_up = tonk
                .reactor
                .repository(&missing_key)
                .branch(tonk_account::MAIN_BRANCH)
                .acquire(&tonk.operator)
                .await
                .unwrap()
                .handle()
                .revision();
            assert!(
                caught_up.is_some(),
                "the catch-up writes the name into the space it reached"
            );

            // Idempotent: a second pass finds nothing stale and writes nothing.
            converge_account_state(&tonk).await.unwrap();
            let settled = tonk
                .reactor
                .repository(&missing_key)
                .branch(tonk_account::MAIN_BRANCH)
                .acquire(&tonk.operator)
                .await
                .unwrap()
                .handle()
                .revision();
            assert_eq!(caught_up, settled, "a converged space receives no write");

            let after_a = tonk
                .reactor
                .repository(&key_a)
                .branch(tonk_account::MAIN_BRANCH)
                .acquire(&tonk.operator)
                .await
                .unwrap()
                .handle()
                .revision();
            let after_c = tonk
                .reactor
                .repository(&key_c)
                .branch(tonk_account::MAIN_BRANCH)
                .acquire(&tonk.operator)
                .await
                .unwrap()
                .handle()
                .revision();
            assert_eq!(
                before_a, after_a,
                "correct target A receives no retry write"
            );
            assert_eq!(
                before_c, after_c,
                "correct target C receives no retry write"
            );
        }
    }

    /// A native `TonkState` on a randomized profile, plus the local root and
    /// account link that make [`ensure_account_state`] reach `Ready`.
    ///
    /// Yields the state, the running access service, and the signed
    /// descriptor. Callers stop the service and clean up the on-disk verifier
    /// repository themselves, the way the offline test does.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) async fn ready_account_state(
        passkey: Option<tonk_worker_api::PasskeyMetadata>,
    ) -> (
        TonkState,
        dialog_common::helpers::Service<
            tonk_access_service::helpers::AccessServiceAddress,
            tonk_access_service::helpers::AccessServer,
        >,
        Ed25519Signer,
        String,
    ) {
        linked_account_state(passkey, true).await
    }

    /// A branch that has synced with its account keeps the library both hold
    /// when the account is taken over again, as the first sweep does after
    /// the move of what an earlier release wrote. Withdrawn, it would be gone
    /// until the sweep installs it anew: the pull brings nothing back.
    #[cfg(not(target_arch = "wasm32"))]
    #[dialog_common::test]
    async fn it_keeps_the_library_of_an_account_it_has_synced_with() {
        let (tonk, service, _root, _remote) = ready_account_state(None).await;
        let (_, swept) = ensure_account_state_swept(&tonk).await;
        swept.expect("the account has the library");

        let taken = hydrate_untrusted(&tonk).await;
        taken.expect("the account is taken over again");
        let held = super::super::repository::retract_local_profile_library(&tonk).await;
        assert_ne!(held.expect("it reads").installations, 0);
        service.stop().await.unwrap();
    }

    /// [`ready_account_state`] against an access service started with
    /// `settings`.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) async fn ready_account_state_with(
        passkey: Option<tonk_worker_api::PasskeyMetadata>,
        settings: tonk_access_service::helpers::AccessServiceSettings,
    ) -> (
        TonkState,
        dialog_common::helpers::Service<
            tonk_access_service::helpers::AccessServiceAddress,
            tonk_access_service::helpers::AccessServer,
        >,
        Ed25519Signer,
        String,
    ) {
        linked_account_state_with(passkey, true, settings).await
    }

    /// A linked account against a real access service. `activated`
    /// decides how far the customer got: `true` is the state every
    /// steady-state test wants — the emailed link opened, the trusted
    /// marker in place — while `false` stops at `Registered`, which is
    /// the state a browser that just signed up is actually in: enrolled,
    /// refused by the gate, and never yet hydrated.
    #[cfg(not(target_arch = "wasm32"))]
    async fn linked_account_state(
        passkey: Option<tonk_worker_api::PasskeyMetadata>,
        activated: bool,
    ) -> (
        TonkState,
        dialog_common::helpers::Service<
            tonk_access_service::helpers::AccessServiceAddress,
            tonk_access_service::helpers::AccessServer,
        >,
        Ed25519Signer,
        String,
    ) {
        linked_account_state_with(passkey, activated, Default::default()).await
    }

    #[cfg(not(target_arch = "wasm32"))]
    async fn linked_account_state_with(
        passkey: Option<tonk_worker_api::PasskeyMetadata>,
        activated: bool,
        settings: tonk_access_service::helpers::AccessServiceSettings,
    ) -> (
        TonkState,
        dialog_common::helpers::Service<
            tonk_access_service::helpers::AccessServiceAddress,
            tonk_access_service::helpers::AccessServer,
        >,
        Ed25519Signer,
        String,
    ) {
        use dialog_varsig::Principal as _;
        use tonk_access_service::helpers::AccessServiceAddress;

        let service = AccessServiceAddress::start(settings).await.unwrap();
        let root = Ed25519Signer::generate().await.unwrap();
        // Hydration syncs the account space, which the access service
        // serves only once its customer has confirmed the emailed
        // activation link.
        if activated {
            service
                .address
                .activate_customer(&root, "worker-account-state@example.com")
                .await
                .unwrap();
        } else {
            service
                .address
                .enroll_customer(&root, "worker-account-state@example.com")
                .await
                .unwrap();
        }
        // The endpoint the account syncs against, not the service root:
        // the remote is the address a link names, and that is `/ucan/`.
        let remote = format!(
            "{}/ucan/",
            service.address.access_service_url.trim_end_matches('/')
        );
        let state = device_on(&root, &remote, passkey).await;
        // The marker only exists once a hydration succeeded, and none
        // can while the customer is still `Registered`: pre-setting it
        // there would put the fixture in a state no real browser reaches.
        if activated {
            state
                .profile
                .secrets()
                .site(
                    crate::credential::branch_site(
                        tonk_account::TRUSTED_BASE_CREDENTIAL_SITE,
                        &state.active_branch,
                    )
                    .as_str(),
                )
                .save(root.did().as_str().as_bytes().to_vec())
                .perform(&state.profile)
                .await
                .unwrap();
        }

        (state, service, root, remote)
    }

    /// A device on a fresh randomized profile, signed in to the account
    /// `root` holds and linked to sync it at `remote`: a local root and
    /// an account link, not yet hydrated.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) async fn device_on(
        root: &Ed25519Signer,
        remote: &str,
        passkey: Option<tonk_worker_api::PasskeyMetadata>,
    ) -> TonkState {
        let name = format!("account-state-worker-test-{}", rand::random::<u64>());
        // The system key belongs to the directory, not the profile name.
        // Keep each device in its own directory so parallel first boots cannot
        // create different system keys in the shared native profile store.
        let directory = dialog_effects::storage::Directory::At(
            std::env::temp_dir()
                .join(&name)
                .to_string_lossy()
                .into_owned(),
        );
        let (storage, profile) = crate::device::open_profile_at(&name, directory.clone())
            .await
            .unwrap();
        let session = crate::session::open(&profile).await.unwrap();
        let reactor = crate::reactor_for(profile.credential().clone());
        let state = TonkState::from_parts(
            session.operator,
            session.expires_at,
            crate::router::repository::PROFILE_BRANCH.to_owned(),
            crate::worker::TonkShared {
                profile,
                storage,
                profile_name: name.clone(),
                reactor,
                admission: Default::default(),
                reject_admission_content_reads: Default::default(),
                retiring: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
                view_bindings: Default::default(),
                bridges: Default::default(),
                sync_queue: Default::default(),
                commands: crate::router::command_providers(),
                clients: Default::default(),
                seed_upgrades: Default::default(),
                account_keys: Default::default(),
                profile_library: Default::default(),
                registry: crate::device::Registry::new(name.clone(), directory),
                profile_transition: Default::default(),
                context_generation: Default::default(),
                profile_swaps: Default::default(),
                profile_hydration: Default::default(),
            },
        );
        crate::router::repository::bootstrap_profile(&state)
            .await
            .unwrap();
        link_device(&state, root, remote, passkey).await;
        state
    }

    /// What a sign-in through `root` leaves on `state`: a fresh
    /// `root -> device` grant persisted as the local root, and the account
    /// link that names `remote`.
    #[cfg(not(target_arch = "wasm32"))]
    async fn link_device(
        state: &TonkState,
        root: &Ed25519Signer,
        remote: &str,
        passkey: Option<tonk_worker_api::PasskeyMetadata>,
    ) {
        use dialog_varsig::Principal as _;

        let root_did = root.did().to_string();
        let credential_id = "account-state-test-credential".to_string();
        let delegation =
            tonk_identity::delegation::mint_device_delegation(root.clone(), &state.profile.did())
                .await
                .unwrap();
        let delegation_hex = hex::encode(delegation.to_bytes().unwrap());
        // The link attaches a provider to an already-persisted local root, so
        // the root has to exist before persist_link will accept it.
        crate::router::identity::persist_root(
            state,
            tonk_worker_api::SaveRootRequest {
                credential_id: credential_id.clone(),
                delegation_hex: delegation_hex.clone(),
                passkey,
                encryption_key: None,
            },
        )
        .await
        .unwrap();
        crate::router::account::persist_link(
            state,
            &tonk_worker_api::AccountLinkRequest {
                provider: "https://accounts.example".to_string(),
                root_did,
                credential_id,
                delegation_hex,
                remote: remote.to_string(),
                initialize_name: false,
            },
        )
        .await
        .unwrap();
    }

    /// Every passkey recorded for the ready account, through its envelopes.
    #[cfg(not(target_arch = "wasm32"))]
    async fn recorded_passkey_facts(
        state: &TonkState,
        ready: &ReadyAccountBranch,
    ) -> Vec<tonk_schema::RecoveryPasskey> {
        read_passkeys(state, ready).await.unwrap()
    }

    /// Remove the on-disk verifier repository from this fixture's isolated
    /// native storage.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn discard(state: TonkState, key: &str) {
        let dialog_effects::storage::Directory::At(root) =
            state.registry.space_location(key).directory
        else {
            panic!("native fixture must use isolated storage");
        };
        let local = std::path::Path::new(&root).join(key);
        drop(state);
        if local.is_dir() {
            std::fs::remove_dir_all(local).unwrap();
        }
    }

    /// Activation writes the fact the bar subscribes to.
    ///
    /// `account/active` resolves only when both `activated-at` and
    /// `provider-address` are present, and the provider comes from the
    /// service's receipt. A device that confirmed elsewhere learns it from
    /// the status probe rather than from the activation page, so this pins
    /// the write itself rather than either caller.
    /// A second account added on its own branch hydrates.
    ///
    /// The profile has one `origin` remote, re-pointed from the first
    /// account to the second, and the branch the worker lands on is a
    /// fresh state over the same storage, as `promote` builds one. Both
    /// have to leave the new branch able to establish its own genesis.
    #[cfg(not(target_arch = "wasm32"))]
    #[dialog_common::test]
    async fn it_hydrates_a_second_account_on_its_own_branch() {
        use dialog_varsig::Principal as _;

        let (state, service, _first, remote) = ready_account_state(None).await;
        assert_eq!(
            ensure_account_state(&state).await,
            AccountStateStatus::Ready,
            "the first account hydrates on main",
        );

        // Onto a fresh branch, the way sign-out and add-account land.
        let withdrawal = super::super::account_devices::begin_withdrawal(&state).await;
        super::super::account::disconnect(&state).await.unwrap();
        super::super::account_devices::finish_withdrawal(&state, withdrawal).await;
        super::super::profile::leave_account(&state).await;
        // The way the worker lands there: a fresh state over the same
        // storage, as `promote` builds one.
        let state = crate::worker::boot_state_with_profile_library(
            state.storage.clone(),
            state.profile_name.clone(),
            state.profile.clone(),
            state.registry.clone(),
            state.profile_library.clone(),
        )
        .await
        .unwrap();
        let landing = state.active_branch.clone();
        assert_ne!(landing, "main", "the profile moved onto a branch");

        // A second account, registered with the same service.
        let second = Ed25519Signer::generate().await.unwrap();
        service
            .address
            .activate_customer(&second, "worker-second-account@example.com")
            .await
            .unwrap();
        let root_did = second.did().to_string();
        let credential_id = "account-state-second-credential".to_string();
        let delegation =
            tonk_identity::delegation::mint_device_delegation(second, &state.profile.did())
                .await
                .unwrap();
        let delegation_hex = hex::encode(delegation.to_bytes().unwrap());
        crate::router::identity::persist_root(
            &state,
            tonk_worker_api::SaveRootRequest {
                credential_id: credential_id.clone(),
                delegation_hex: delegation_hex.clone(),
                passkey: None,
                encryption_key: None,
            },
        )
        .await
        .unwrap();
        crate::router::account::persist_link(
            &state,
            &tonk_worker_api::AccountLinkRequest {
                provider: "https://accounts.example".to_string(),
                root_did,
                credential_id,
                delegation_hex,
                remote,
                initialize_name: false,
            },
        )
        .await
        .unwrap();

        assert_eq!(
            ensure_account_state(&state).await,
            AccountStateStatus::Ready,
            "the second account hydrates on {landing}",
        );
        require_ready_account_state(&state)
            .await
            .expect("the branch is ready to rename on");

        // A remote of its own: dialog keeps a remote branch's last-seen
        // head under the remote's name, so a shared `origin` would hand
        // the second account the first one's head.
        let repository = dialog_repository::Repository::from(state.profile.did());
        let mut followed = Vec::new();
        for name in ["main", landing.as_str()] {
            let branch = repository
                .branch(name)
                .open()
                .perform(&state.operator)
                .await
                .unwrap();
            match tonk_account::peer::upstream(&branch) {
                Some(dialog_repository::Upstream::Remote { remote, .. }) => followed.push(remote),
                other => panic!("{name} follows {other:?}, not an account remote"),
            }
        }
        assert!(
            !followed[0].same(&followed[1]),
            "each account's branch follows a remote named for that account"
        );

        // The access branch is the branch the profile is on. Adopting
        // through a fixed `main` would pull the FIRST account's access
        // branch with the second account's authority, which no delegation
        // proves, and the sweep would refuse every proof from then on.
        assert!(
            adopt_account_access(&state).await,
            "the second account's authority is adopted on {landing}",
        );
    }

    /// A device leaving the account publishes what it wrote: by pushing at
    /// once when no other device pushed since its last sweep, and by
    /// merging what another device pushed first when one did.
    #[cfg(not(target_arch = "wasm32"))]
    #[dialog_common::test]
    async fn it_publishes_its_last_writes_whether_or_not_another_device_pushed() {
        async fn name(state: &TonkState, name: &str) {
            use tonk_schema::prelude::DidExt as _;
            state
                .reactor
                .profile_repository()
                .branch(&state.active_branch)
                .transaction()
                .assert(tonk_schema::ProfileName::new(
                    state.profile.did().this(),
                    name.to_string(),
                ))
                .commit()
                .perform(&state.operator)
                .await
                .unwrap();
        }
        async fn head(state: &TonkState) -> Option<dialog_repository::Revision> {
            state
                .reactor
                .profile_repository()
                .branch(&state.active_branch)
                .acquire(&state.operator)
                .await
                .unwrap()
                .handle()
                .revision()
        }

        let (home, _service, root, remote) = ready_account_state(None).await;
        let (_, swept) = ensure_account_state_swept(&home).await;
        swept.unwrap();
        let device = device_on(&root, &remote, None).await;
        let (_, swept) = ensure_account_state_swept(&device).await;
        swept.unwrap();
        // The other device's first sweep pushed; catch up with it.
        let (_, swept) = ensure_account_state_swept(&home).await;
        swept.unwrap();

        name(&home, "home, nobody else pushed").await;
        assert_eq!(
            pull_and_push_account_main(&home).await.unwrap(),
            Published::Pushed,
            "nothing to merge, so nothing is pulled",
        );
        let (_, swept) = ensure_account_state_swept(&device).await;
        swept.unwrap();
        assert_eq!(
            head(&device).await,
            head(&home).await,
            "the other device adopts what the leaving one pushed",
        );

        name(&device, "device, pushed first").await;
        push_account_main(&device).await.unwrap();
        name(&home, "home, behind the other device").await;
        assert_eq!(
            pull_and_push_account_main(&home)
                .await
                .expect("an out-of-date push pulls and pushes again"),
            Published::PulledAndPushed,
        );
        let (_, swept) = ensure_account_state_swept(&device).await;
        swept.unwrap();
        assert_eq!(
            head(&device).await,
            head(&home).await,
            "the leaving device published a merge of both",
        );
    }

    /// A profile switch publishes the account branch itself, so a sweep
    /// that would push the same blocks alongside it waits until it ends.
    #[cfg(not(target_arch = "wasm32"))]
    #[dialog_common::test]
    async fn it_defers_an_account_sweep_while_a_profile_switch_runs() {
        let (home, _service, _root, _remote) = ready_account_state(None).await;
        let key = require_ready_account_state(&home).await.unwrap().key;
        let transition = std::sync::Arc::clone(&home.profile_transition);
        let state: crate::router::AppState = std::sync::Arc::new(crate::StateLock::new(home));

        let switching = transition.lock().await;
        let deferred = crate::router::sync_repository(&state, &key).await;
        assert!(
            deferred
                .as_ref()
                .is_err_and(|error| error.contains("deferred")),
            "a sweep during a switch is deferred, not run: {deferred:?}",
        );

        drop(switching);
        crate::router::sync_repository(&state, &key)
            .await
            .expect("the sweep runs once the switch has ended");
    }

    /// A remote account may still contain a revoked grant for this device.
    /// Hydration must preserve the replacement selected by persist_root, and
    /// the device must read and publish through the real service without a restart.
    #[cfg(not(target_arch = "wasm32"))]
    #[dialog_common::test]
    async fn it_keeps_the_current_device_grant_after_account_hydration() {
        for already_hydrated in [false, true] {
            let (home, service, root, remote) = ready_account_state(None).await;
            let (_, swept) = ensure_account_state_swept(&home).await;
            swept.unwrap();
            let device = device_on(&root, &remote, None).await;
            let old = super::super::identity::local_root(&device)
                .await
                .unwrap()
                .delegation;
            crate::onboarding::describe_device_link(&home, &old, "diagnostic device".into())
                .await
                .unwrap();
            push_account_main(&home).await.unwrap();
            if already_hydrated {
                let (_, swept) = ensure_account_state_swept(&device).await;
                swept.unwrap();
            }
            let artifact = tonk_identity::revocation::mint_root_revocation(
                root.clone(),
                &old,
                &old.proof_cids()[0],
            )
            .await
            .unwrap();
            let response = reqwest::Client::new()
                .post(service.address.ucan_endpoint())
                .header(reqwest::header::CONTENT_TYPE, "application/cbor")
                .body(artifact)
                .timeout(std::time::Duration::from_secs(10))
                .send()
                .await
                .unwrap();
            assert!(response.status().is_success());
            link_device(&device, &root, &remote, None).await;
            let current = super::super::identity::local_root(&device)
                .await
                .unwrap()
                .delegation;
            assert_ne!(old.proof_cids(), current.proof_cids());
            let before = device
                .reactor
                .profile_repository()
                .branch(&device.active_branch)
                .acquire(&device.operator)
                .await
                .unwrap();
            let held = before
                .handle()
                .delegations()
                .issued_to(device.profile.did())
                .perform(&device.operator)
                .await
                .unwrap();
            assert!(
                !held
                    .iter()
                    .any(|grant| grant.0.proof_cids() == old.proof_cids()),
                "root installation must remove the old grant before hydration"
            );
            drop(before);
            // The approving browser retains both grants: its cleanup only
            // reconciles its OWN canonical device grant.
            crate::onboarding::describe_device_link(&home, &current, "diagnostic device".into())
                .await
                .unwrap();
            let (_, swept) = ensure_account_state_swept(&home).await;
            swept.unwrap();
            let (_, swept) = ensure_account_state_swept(&device).await;
            swept.unwrap();
            let branch = device
                .reactor
                .profile_repository()
                .branch(&device.active_branch)
                .acquire(&device.operator)
                .await
                .unwrap();
            let held = branch
                .handle()
                .delegations()
                .issued_to(device.profile.did())
                .perform(&device.operator)
                .await
                .unwrap();
            assert!(
                held.iter()
                    .any(|grant| grant.0.proof_cids() == current.proof_cids())
            );
            assert!(
                !held
                    .iter()
                    .any(|grant| grant.0.proof_cids() == old.proof_cids()),
                "hydration restored the revoked grant (already_hydrated={already_hydrated})"
            );
            drop(branch);

            // Exercise both directions through the access service with the
            // refreshed prover, without restarting or repairing the device.
            rename_display_name(&device, "Published with the replacement grant")
                .await
                .unwrap();
            push_account_main(&device).await.unwrap();
            let (_, swept) = ensure_account_state_swept(&home).await;
            swept.unwrap();
            assert_eq!(
                super::super::account_devices::account_display_name(&home)
                    .await
                    .as_deref(),
                Some("Published with the replacement grant")
            );
            rename_display_name(&home, "Read with the replacement grant")
                .await
                .unwrap();
            push_account_main(&home).await.unwrap();
            let (_, swept) = ensure_account_state_swept(&device).await;
            swept.unwrap();
            assert_eq!(
                super::super::account_devices::account_display_name(&device)
                    .await
                    .as_deref(),
                Some("Read with the replacement grant")
            );
            service.stop().await.unwrap();
        }
    }

    /// A device that signs out and back in keeps pulling its account.
    ///
    /// A device joining an account in use retains its grant on a branch
    /// whose tree has already grown past one leaf, so the grant's blob
    /// record rides a buffer above the leaves. Sign-out retracts it there,
    /// and its own push is then refused, since the branch no longer proves
    /// the device. Signing back in pulls that unpushed retraction together
    /// with what another device pushed meanwhile, and the pull's download
    /// took the superseded record for a live one: it asked for the grant's
    /// blob, which the tree no longer references, and failed with
    /// "Revision references blob …, which is not present". Every pull
    /// after that failed the same way, so nothing the account changed
    /// elsewhere reached the device again.
    /// A pull asked to download what it adopts never leaves the profile's
    /// access branch on a head whose blocks the device lacks, even when it
    /// stops between the two, as a service worker the browser terminates
    /// does.
    ///
    /// The account rides the profile's `main`, and another device moved
    /// it. With nothing of its own to merge, this device's pull adopts the
    /// other device's tree by its root and reads none of it. Had the head
    /// moved before the download, the branch the proof walk reads would
    /// name nodes the device never held, every proof that would fetch them
    /// would need them first, and the profile would not open again.
    /// tonk.foundation's worker failed that way: "Failed to open profile:
    /// ... Authorization could not be evaluated: candidate scan failed".
    #[cfg(not(target_arch = "wasm32"))]
    #[dialog_common::test]
    async fn it_downloads_the_account_before_its_head_moves() {
        pull_the_account_and_stop_when_its_head_moves(true).await;
    }

    /// Any pull of the profile's own repository downloads what it adopts,
    /// whoever asks for it: a caller that pulls the account branch as it
    /// would a space's leaves the profile openable too.
    #[cfg(not(target_arch = "wasm32"))]
    #[dialog_common::test]
    async fn it_downloads_the_account_whoever_pulls_it() {
        pull_the_account_and_stop_when_its_head_moves(false).await;
    }

    /// The account moves on another device, twice, and this device pulls
    /// it through its reactor, with or without asking for the download,
    /// stopping each pull the moment the head moves. The profile must
    /// open from storage afterwards.
    #[cfg(not(target_arch = "wasm32"))]
    async fn pull_the_account_and_stop_when_its_head_moves(download: bool) {
        use dialog_corpus::{Fact, Instruction, Value};
        use std::future::{Future as _, poll_fn};
        use std::task::Poll;

        let (home, _service, root, remote) = ready_account_state(None).await;
        assert_eq!(ensure_account_state(&home).await, AccountStateStatus::Ready);
        let device = device_on(&root, &remote, None).await;
        for state in [&device, &home, &device] {
            let (status, swept) = ensure_account_state_swept(state).await;
            assert_eq!(status, AccountStateStatus::Ready);
            swept.unwrap();
        }
        assert_eq!(
            device.active_branch,
            crate::router::repository::PROFILE_BRANCH,
            "the account rides the profile's main"
        );

        for round in 0..2u128 {
            // The other device writes to the account and publishes it.
            home.reactor
                .profile_repository()
                .branch(&home.active_branch)
                .acquire(&home.operator)
                .await
                .unwrap()
                .handle()
                .transaction()
                .integrate(
                    std::iter::once(Instruction::Assert(
                        Fact {
                            the: "test/round".parse().expect("a valid attribute"),
                            of: format!("test:round-{round}")
                                .parse()
                                .expect("a valid entity"),
                            is: Value::UnsignedInt(round),
                        },
                        dialog_corpus::Cardinality::Many,
                    ))
                    .collect(),
                )
                .commit()
                .publish()
                .perform(&home.operator)
                .await
                .unwrap();
            let (_, swept) = ensure_account_state_swept(&home).await;
            swept.unwrap();

            // This device pulls the account with its download, and stops
            // the moment its head moves.
            let main = device
                .reactor
                .profile_repository()
                .branch(&device.active_branch)
                .acquire(&device.operator)
                .await
                .unwrap();
            let before = main.handle().revision();
            let pull = device
                .reactor
                .profile_repository()
                .branch(&device.active_branch)
                .pull(if download {
                    dialog_repository::Download::Operational
                } else {
                    dialog_repository::Download::MinimalRanges
                });
            let mut pulling = Box::pin(pull.perform(&device.operator));
            loop {
                let polled = poll_fn(|context| Poll::Ready(pulling.as_mut().poll(context))).await;
                if let Poll::Ready(pulled) = polled {
                    pulled
                        .unwrap_or_else(|error| panic!("round {round}: the pull failed: {error}"));
                    break;
                }
                if main.handle().revision() != before {
                    break;
                }
                tokio::task::yield_now().await;
            }
            drop(pulling);
            assert_ne!(
                main.handle().revision(),
                before,
                "round {round}: the device takes the account's head"
            );
        }

        // The device restarts: its profile opens from storage again.
        let name = device.profile_name.clone();
        let directory = device.registry.directory.clone();
        drop(device);
        if let Err(error) = crate::device::open_profile_at(&name, directory).await {
            panic!("the profile does not open after a restart: {error}");
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[dialog_common::test]
    async fn it_pulls_the_account_after_signing_out_and_back_in() {
        use dialog_corpus::{Fact, Instruction, Value};
        use dialog_varsig::Principal as _;
        use std::sync::Arc;

        const RENAMED: &str = "Renamed on the other device";

        let (home, _service, root, remote) = ready_account_state(None).await;
        assert_eq!(ensure_account_state(&home).await, AccountStateStatus::Ready);

        // An account in use: enough facts that its tree has an index node.
        let facts: Vec<_> = (0..2048)
            .map(|n| {
                Instruction::Assert(
                    Fact {
                        the: "test/fact".parse().expect("a valid attribute"),
                        of: format!("test:{n}").parse().expect("a valid entity"),
                        is: Value::UnsignedInt(n),
                    },
                    dialog_corpus::Cardinality::Many,
                )
            })
            .collect();
        home.reactor
            .profile_repository()
            .branch(&home.active_branch)
            .acquire(&home.operator)
            .await
            .unwrap()
            .handle()
            .transaction()
            .integrate(facts.into_iter().collect())
            .commit()
            .publish()
            .perform(&home.operator)
            .await
            .unwrap();
        push_account_main(&home).await.unwrap();

        // A second device signs in; its sweep retains its grant.
        let device = device_on(&root, &remote, None).await;
        let (status, swept) = ensure_account_state_swept(&device).await;
        assert_eq!(status, AccountStateStatus::Ready);
        swept.unwrap();

        let device = Arc::new(crate::StateLock::new(device));
        super::super::profiles::sign_out(&device, None)
            .await
            .unwrap();

        // The account changes on the first device.
        rename_display_name(&home, RENAMED).await.unwrap();
        let (_, swept) = ensure_account_state_swept(&home).await;
        swept.unwrap();

        // Signing back in returns to the branch that follows the account
        // and links it again.
        let device = super::super::profiles::for_account(device, &root.did(), None)
            .await
            .unwrap();
        link_device(&device, &root, &remote, None).await;
        let (status, swept) = ensure_account_state_swept(&device).await;
        assert_eq!(status, AccountStateStatus::Ready);
        swept.expect("the account pulls after signing back in");
        assert_eq!(
            super::super::account_devices::account_display_name(&device)
                .await
                .as_deref(),
            Some(RENAMED),
            "the rename made on the other device arrives",
        );
    }

    /// Signing out pushes the retraction of this device's rows, so the
    /// account's other devices stop listing it.
    ///
    /// The push has to run while the device can still prove it may reach
    /// the account: before the chain it retained is retracted. Retracting
    /// the chain first refused this push every time, and refused, now and
    /// then, a write sign-out made after it.
    #[cfg(not(target_arch = "wasm32"))]
    #[dialog_common::test]
    async fn it_retracts_its_device_rows_from_the_account_on_sign_out() {
        use std::sync::Arc;

        async fn listed(state: &TonkState) -> Vec<String> {
            let main = state
                .reactor
                .profile_repository()
                .branch(&state.active_branch)
                .acquire(&state.operator)
                .await
                .unwrap();
            tonk_schema::device_link::device_links(main.handle(), &state.operator)
                .await
                .unwrap()
                .into_iter()
                .map(|(_, did)| did)
                .collect()
        }

        let (home, _service, root, remote) = ready_account_state(None).await;
        assert_eq!(ensure_account_state(&home).await, AccountStateStatus::Ready);
        let device = device_on(&root, &remote, None).await;
        let (status, swept) = ensure_account_state_swept(&device).await;
        assert_eq!(status, AccountStateStatus::Ready);
        swept.unwrap();
        let own = device.profile.did().to_string();

        let (_, swept) = ensure_account_state_swept(&home).await;
        swept.unwrap();
        assert!(
            listed(&home).await.contains(&own),
            "the other device is listed once it links"
        );

        let device = Arc::new(crate::StateLock::new(device));
        super::super::profiles::sign_out(&device, None)
            .await
            .unwrap();

        let (_, swept) = ensure_account_state_swept(&home).await;
        swept.unwrap();
        assert!(
            !listed(&home).await.contains(&own),
            "the signed-out device's rows leave the account"
        );
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[dialog_common::test]
    async fn it_records_the_activation_the_bar_subscribes_to() {
        use tonk_account::customer::CustomerStatus;
        use tonk_schema::{AccountActive, AccountRegistered};

        let (state, service, _root, _remote) = ready_account_state(None).await;
        assert_eq!(
            ensure_account_state(&state).await,
            AccountStateStatus::Ready
        );
        let ready = require_ready_account_state(&state).await.unwrap();
        let account = super::super::identity::root_did(&state).await.unwrap();

        // Enrollment: registered, and nothing more. The service names no
        // provider until the emailed link is opened.
        super::super::customer::record_customer_status(
            &state,
            CustomerStatus::Registered,
            "person@example.com",
            None,
        )
        .await
        .unwrap();

        let branch = state
            .reactor
            .profile_repository()
            .branch(&state.active_branch)
            .acquire(&state.operator)
            .await
            .unwrap();
        let registered: Vec<AccountRegistered> = branch
            .handle()
            .query()
            .select(Query::<AccountRegistered> {
                this: Term::from(account.this()),
                registered_at: Term::var("registered_at"),
                email: Term::var("email"),
                provider: Term::var("provider"),
            })
            .perform(&state.operator)
            .try_vec()
            .await
            .unwrap();
        assert_eq!(registered.len(), 1, "enrollment records the registration");

        let active: Vec<AccountActive> = branch
            .handle()
            .query()
            .select(Query::<AccountActive> {
                this: Term::from(account.this()),
                activated_at: Term::var("activated_at"),
            })
            .perform(&state.operator)
            .try_vec()
            .await
            .unwrap();
        assert!(active.is_empty(), "an enrolled account is not yet served");

        // Activation, as the receipt reports it.
        super::super::customer::record_customer_status(
            &state,
            CustomerStatus::Active,
            "person@example.com",
            Some("http://localhost:8080/ucan/"),
        )
        .await
        .unwrap();

        let active: Vec<AccountActive> = branch
            .handle()
            .query()
            .select(Query::<AccountActive> {
                this: Term::from(account.this()),
                activated_at: Term::var("activated_at"),
            })
            .perform(&state.operator)
            .try_vec()
            .await
            .unwrap();
        assert_eq!(active.len(), 1, "activation records the served fact");
        assert!(active[0].activated_at.0 > 0, "carrying when it happened");

        // Where the account syncs rides on the REGISTRATION: it is known at
        // enrollment and unchanged by activation, so a client attaches its
        // remote immediately and learns it was activated from the gate
        // answering 200 instead of 403 — not from asking a status endpoint.
        let registered: Vec<AccountRegistered> = branch
            .handle()
            .query()
            .select(Query::<AccountRegistered> {
                this: Term::from(account.this()),
                registered_at: Term::var("registered_at"),
                email: Term::var("email"),
                provider: Term::var("provider"),
            })
            .perform(&state.operator)
            .try_vec()
            .await
            .unwrap();
        assert_eq!(
            registered[0].provider(),
            "http://localhost:8080/ucan/",
            "the registration names where to sync"
        );

        service.stop().await.unwrap();
        discard(state, &ready.key);
    }

    /// Accounts enrolled before registration became a replicated fact still
    /// carry the verified address in their device-local customer record. The
    /// ordinary boot sweep promotes that record once, so settings and a newly
    /// linked device can read the address from profile main.
    #[cfg(not(target_arch = "wasm32"))]
    #[dialog_common::test]
    async fn it_migrates_a_legacy_customer_record_during_account_startup() {
        use tonk_account::customer::CustomerStatus;

        let (state, service, root, remote) = ready_account_state(None).await;
        super::super::customer::save_customer(
            &state,
            &super::super::customer::CustomerRecord {
                customer: root.did().to_string(),
                email: "legacy@example.com".to_string(),
                status: CustomerStatus::Active,
                enrolled_at: 1,
            },
        )
        .await
        .unwrap();
        assert_eq!(
            super::super::customer::account_registration(&state)
                .await
                .email,
            None,
            "the fixture starts with only the legacy record"
        );

        assert_eq!(
            ensure_account_state(&state).await,
            AccountStateStatus::Ready
        );

        let registration = super::super::customer::account_registration(&state).await;
        assert_eq!(registration.email.as_deref(), Some("legacy@example.com"));
        assert_eq!(registration.provider.as_deref(), Some(remote.as_str()));

        let ready = require_ready_account_state(&state).await.unwrap();
        service.stop().await.unwrap();
        discard(state, &ready.key);
    }

    /// The account db's record of a provisioned space, round-tripped:
    /// recording a provider makes the `SpaceProvider` fact present —
    /// what lets a share skip `/provider/add` — and retraction (what
    /// the sync engine does when the gate stops serving the subject)
    /// returns the space to local-only. Both write the ACCOUNT's did as
    /// the value, so every replica asserts the identical fact.
    #[cfg(not(target_arch = "wasm32"))]
    #[dialog_common::test]
    async fn it_records_and_retracts_the_space_provider() {
        use tonk_schema::SpaceProvider;

        let (state, service, _root, _remote) = ready_account_state(None).await;
        assert_eq!(
            ensure_account_state(&state).await,
            AccountStateStatus::Ready
        );
        let ready = require_ready_account_state(&state).await.unwrap();
        let account = super::super::identity::root_did(&state).await.unwrap();
        let space: dialog_varsig::Did = "did:key:z6MknYwGXCDLuJnBUR4bbWFPiD2Saos16CHQQ2ex6U1Ti2t"
            .parse()
            .unwrap();

        async fn recorded(
            state: &crate::worker::TonkState,
            space: &dialog_varsig::Did,
        ) -> Vec<SpaceProvider> {
            let branch = state
                .reactor
                .profile_repository()
                .branch(&state.active_branch)
                .acquire(&state.operator)
                .await
                .unwrap();
            branch
                .handle()
                .query()
                .select(Query::<SpaceProvider> {
                    this: Term::from(space.this()),
                    provider: Term::var("provider"),
                })
                .perform(&state.operator)
                .try_vec()
                .await
                .unwrap()
        }

        assert!(
            recorded(&state, &space).await.is_empty(),
            "a fresh space records no provider"
        );

        super::super::customer::record_space_provider(&state, &space).await;
        let rows = recorded(&state, &space).await;
        assert_eq!(rows.len(), 1, "provisioning records the provider");
        assert_eq!(
            rows[0].provider.0,
            account.this(),
            "the value is the providing account"
        );

        // Re-recording converges rather than accumulating: the value is
        // the account did, identical from every writer.
        super::super::customer::record_space_provider(&state, &space).await;
        assert_eq!(recorded(&state, &space).await.len(), 1);

        super::super::customer::retract_space_provider(&state, &space).await;
        assert!(
            recorded(&state, &space).await.is_empty(),
            "retraction returns the space to local-only"
        );

        service.stop().await.unwrap();
        discard(state, &ready.key);
    }

    /// The registering browser's whole wait, end to end: enrolled and
    /// refused, activated somewhere else, noticed at the FIRST sweep the
    /// gate serves. Every other test here starts `Active` with the
    /// trusted marker pre-set, so none of them ran this lifecycle — and
    /// the live flow broke exactly inside it: a browser that had never
    /// hydrated sat on "awaiting confirmation" watching its pulls turn
    /// from 403 to 200 with nothing recording the transition.
    #[cfg(not(target_arch = "wasm32"))]
    #[dialog_common::test]
    async fn it_notices_activation_at_the_first_served_sweep() {
        use tonk_account::customer::CustomerStatus;
        use tonk_schema::AccountActive;

        let (state, service, _root, remote) = linked_account_state(None, false).await;
        // What enrollment records on the device: registered, and where
        // the account will sync — the receipt names the provider now.
        super::super::customer::record_customer_status(
            &state,
            CustomerStatus::Registered,
            "worker-account-state@example.com",
            Some(&remote),
        )
        .await
        .unwrap();

        // While the customer is `Registered` the gate refuses the
        // sweep, and nothing may claim the account is served.
        let (status, swept) = ensure_account_state_swept(&state).await;
        assert!(
            status != AccountStateStatus::Ready || swept.is_err(),
            "the gate refuses while awaiting activation, got {status:?} / {swept:?}"
        );
        let account = super::super::identity::root_did(&state).await.unwrap();
        let branch = state
            .reactor
            .profile_repository()
            .branch(&state.active_branch)
            .acquire(&state.operator)
            .await
            .unwrap();
        let read_active = || async {
            let rows: Vec<AccountActive> = branch
                .handle()
                .query()
                .select(Query::<AccountActive> {
                    this: Term::from(account.this()),
                    activated_at: Term::var("activated_at"),
                })
                .perform(&state.operator)
                .try_vec()
                .await
                .unwrap();
            rows
        };
        assert!(
            read_active().await.is_empty(),
            "no sweep may record activation the gate has not granted"
        );

        // The emailed link is opened somewhere this browser cannot see.
        service
            .address
            .confirm_email("worker-account-state@example.com")
            .await
            .unwrap();

        // The next sweep is served, and being served IS the signal: it
        // must both hydrate and record the fact the ceremony waits on,
        // in this same pass — not on some later one.
        let (status, swept) = ensure_account_state_swept(&state).await;
        assert_eq!(
            status,
            AccountStateStatus::Ready,
            "the first served sweep hydrates"
        );
        swept.unwrap();
        assert_eq!(
            read_active().await.len(),
            1,
            "and records the activation the confirm row waits on"
        );
        assert!(
            matches!(
                super::super::customer::registration(&state).await,
                super::super::customer::Registration::Served { .. }
            ),
            "the registration reads served"
        );

        let ready = require_ready_account_state(&state).await.unwrap();
        service.stop().await.unwrap();
        discard(state, &ready.key);
    }

    /// A sweep of an ALREADY-READY account records the activation.
    ///
    /// The browser that enrolled holds the trusted marker from the moment
    /// it created the account, so every later sweep takes the ready arm
    /// and never the first-hydration one. Activation was recorded on the
    /// hydrate arm alone, so that browser's "awaiting confirmation" row
    /// waited on a fact nothing there would ever write: opening the
    /// emailed link changed every other device and left the screen that
    /// sent you there saying "awaiting confirmation" forever.
    ///
    /// The pull inside the sweep is the signal. It goes through only
    /// because the gate served this account, so a sweep that completes IS
    /// the 403 -> 200 transition, and that is what writes `activated-at`.
    #[cfg(not(target_arch = "wasm32"))]
    #[dialog_common::test]
    async fn it_records_the_activation_when_a_ready_account_syncs() {
        use tonk_schema::AccountActive;

        let (state, service, _root, _remote) = ready_account_state(None).await;
        // The first sweep hydrates. The second is the one under test: the
        // marker matches now, which is the enrolling browser's every sweep.
        assert_eq!(
            ensure_account_state(&state).await,
            AccountStateStatus::Ready
        );
        let ready = require_ready_account_state(&state).await.unwrap();
        let account = super::super::identity::root_did(&state).await.unwrap();

        // Enrolled and not yet confirmed: the only state with a
        // transition to observe, and the state the browser that just
        // signed up is actually in.
        super::super::customer::record_customer_status(
            &state,
            tonk_account::customer::CustomerStatus::Registered,
            "person@example.com",
            None,
        )
        .await
        .unwrap();

        // Clear what the hydrating sweep recorded, so what is asserted
        // below can only have come from the ready arm.
        let branch = state
            .reactor
            .profile_repository()
            .branch(&state.active_branch)
            .acquire(&state.operator)
            .await
            .unwrap();
        let recorded: Vec<AccountActive> = branch
            .handle()
            .query()
            .select(Query::<AccountActive> {
                this: Term::from(account.this()),
                activated_at: Term::var("activated_at"),
            })
            .perform(&state.operator)
            .try_vec()
            .await
            .unwrap();
        for row in recorded {
            branch
                .handle()
                .transaction()
                .retract(row)
                .commit()
                .publish()
                .perform(&state.operator)
                .await
                .unwrap();
        }
        let cleared: Vec<AccountActive> = branch
            .handle()
            .query()
            .select(Query::<AccountActive> {
                this: Term::from(account.this()),
                activated_at: Term::var("activated_at"),
            })
            .perform(&state.operator)
            .try_vec()
            .await
            .unwrap();
        assert!(cleared.is_empty(), "nothing says served going in");

        let (status, swept) = ensure_account_state_swept(&state).await;
        assert_eq!(status, AccountStateStatus::Ready, "the marker matches");
        swept.unwrap();

        let active: Vec<AccountActive> = branch
            .handle()
            .query()
            .select(Query::<AccountActive> {
                this: Term::from(account.this()),
                activated_at: Term::var("activated_at"),
            })
            .perform(&state.operator)
            .try_vec()
            .await
            .unwrap();
        assert_eq!(
            active.len(),
            1,
            "a served sync records the fact the confirm row waits on"
        );
        assert!(active[0].activated_at.0 > 0, "carrying when it happened");

        service.stop().await.unwrap();
        discard(state, &ready.key);
    }

    /// An account that is already active is not written again.
    ///
    /// The sweep runs on a heartbeat, so an unconditional assert would
    /// commit a cardinality-one row it already holds every time round --
    /// a transaction, a branch head and a push, forever, to record
    /// something that cannot change again. Activation is one-way: once
    /// the fact is there nobody is waiting on it, so there is nothing
    /// left to watch for.
    ///
    /// Pinned on the timestamp, which is what a rewrite would move.
    #[cfg(not(target_arch = "wasm32"))]
    #[dialog_common::test]
    async fn it_stops_watching_once_the_account_is_active() {
        use tonk_schema::AccountActive;

        let (state, service, _root, remote) = ready_account_state(None).await;
        assert_eq!(
            ensure_account_state(&state).await,
            AccountStateStatus::Ready
        );
        let ready = require_ready_account_state(&state).await.unwrap();
        let account = super::super::identity::root_did(&state).await.unwrap();

        // Active, and recorded a while ago. The provider is the fixture's
        // own service: naming another address would repoint the upstream
        // and the sweeps below would fail on the network rather than on
        // what they are here to observe.
        super::super::customer::record_customer_status(
            &state,
            tonk_account::customer::CustomerStatus::Active,
            "person@example.com",
            Some(&remote),
        )
        .await
        .unwrap();

        let branch = state
            .reactor
            .profile_repository()
            .branch(&state.active_branch)
            .acquire(&state.operator)
            .await
            .unwrap();
        let read = || async {
            let rows: Vec<AccountActive> = branch
                .handle()
                .query()
                .select(Query::<AccountActive> {
                    this: Term::from(account.this()),
                    activated_at: Term::var("activated_at"),
                })
                .perform(&state.operator)
                .try_vec()
                .await
                .unwrap();
            rows
        };
        let before = read().await;
        assert_eq!(before.len(), 1, "active going in");

        // Two more heartbeats.
        for _ in 0..2 {
            let (status, swept) = ensure_account_state_swept(&state).await;
            assert_eq!(status, AccountStateStatus::Ready);
            swept.unwrap();
        }

        let after = read().await;
        assert_eq!(after.len(), 1, "still one row");
        assert_eq!(
            after[0].activated_at.0, before[0].activated_at.0,
            "the sweep left the activation alone rather than restamping it"
        );

        service.stop().await.unwrap();
        discard(state, &ready.key);
    }

    /// A passkey's own row lands on the custody DID its envelope is
    /// addressed to, and is reachable from the account through that
    /// envelope's sender.
    ///
    /// This replaces two tests that pinned a sweep reading the local root:
    /// the row is keyed per passkey now, and only the ceremony holds both
    /// the custody DID and the creation label, so the sweep had nothing to
    /// key on and was retired.
    #[cfg(not(target_arch = "wasm32"))]
    #[dialog_common::test]
    async fn it_records_a_passkey_against_the_custody_its_envelope_names() {
        use dialog_varsig::Principal as _;

        let (state, service, _root, _remote) = ready_account_state(None).await;
        assert_eq!(
            ensure_account_state(&state).await,
            AccountStateStatus::Ready
        );
        let ready = require_ready_account_state(&state).await.unwrap();
        assert!(
            recorded_passkey_facts(&state, &ready).await.is_empty(),
            "nothing is recorded before a ceremony runs"
        );

        let custody = dialog_credentials::Ed25519Signer::import(&[21u8; 32])
            .await
            .unwrap()
            .did();
        super::super::customer::record_custody_cell(
            &state,
            custody.as_ref(),
            &hex::encode([9u8; 16]),
            Some(tonk_worker_api::PasskeyMetadata {
                created_at: 1_754_380_800,
                created_on: "Chrome on macOS".to_string(),
            }),
            "credential-one",
            Some("person@example.com"),
        )
        .await
        .unwrap();

        let recorded = recorded_passkey_facts(&state, &ready).await;
        assert_eq!(recorded.len(), 1, "one passkey, found through its envelope");
        assert_eq!(recorded[0].this, custody.this(), "keyed on the custody");
        assert_eq!(recorded[0].credential_id.0, "credential-one");
        assert_eq!(recorded[0].seconds(), 1_754_380_800);
        assert_eq!(recorded[0].created_on.0, "Chrome on macOS");

        // A second passkey is a second row rather than a merge — what the
        // account-keyed shape could not do.
        let other = dialog_credentials::Ed25519Signer::import(&[22u8; 32])
            .await
            .unwrap()
            .did();
        super::super::customer::record_custody_cell(
            &state,
            other.as_ref(),
            &hex::encode([8u8; 16]),
            Some(tonk_worker_api::PasskeyMetadata {
                created_at: 1_754_380_900,
                created_on: "Safari on iOS".to_string(),
            }),
            "credential-two",
            Some("person@example.com"),
        )
        .await
        .unwrap();

        let recorded = recorded_passkey_facts(&state, &ready).await;
        assert_eq!(recorded.len(), 2, "two passkeys are two rows");
        assert_eq!(
            recorded[0].created_on.0, "Safari on iOS",
            "newest first, each keeping its own clock and label"
        );

        service.stop().await.unwrap();
        discard(state, &ready.key);
    }

    /// The recipient a ceremony recorded on the local root is published
    /// as the account's encryption key, and a seed taken into custody is
    /// held sealed to the account the profile acts for.
    #[cfg(not(target_arch = "wasm32"))]
    #[dialog_common::test]
    async fn it_publishes_the_encryption_key_and_custodies_a_seed() {
        use dialog_credentials::key::ExtractableKey as _;
        use dialog_varsig::Principal as _;
        use tonk_identity::envelope::AccountSecret;

        let (state, service, root, _remote) = ready_account_state(None).await;
        assert_eq!(
            ensure_account_state(&state).await,
            AccountStateStatus::Ready
        );
        let ready = require_ready_account_state(&state).await.unwrap();

        // A device that only linked recorded no recipient: nothing to seed.
        assert!(!seed_sealed_inbox(&state).await);
        assert_eq!(read_sealed_inbox(&state, &ready).await.unwrap(), None);

        // A ceremony that held the secret re-saves the root with the recipient.
        let account = AccountSecret::from_bytes(Zeroizing::new([5u8; 32]));
        let recipient = account.secret().did();
        let grant =
            tonk_identity::delegation::mint_device_delegation(root.clone(), &state.profile.did())
                .await
                .unwrap();
        crate::router::identity::persist_root(
            &state,
            tonk_worker_api::SaveRootRequest {
                credential_id: "credential".to_string(),
                delegation_hex: hex::encode(grant.to_bytes().unwrap()),
                passkey: None,
                encryption_key: Some(recipient.to_string()),
            },
        )
        .await
        .unwrap();
        assert!(seed_sealed_inbox(&state).await);
        assert!(!seed_sealed_inbox(&state).await, "already published");
        assert_eq!(
            read_sealed_inbox(&state, &ready).await.unwrap(),
            Some(recipient.clone())
        );

        // A seed that does not derive the subject is refused.
        let seed = Zeroizing::new([7u8; 32]);
        let subject =
            <dialog_credentials::Ed25519Signer<dialog_credentials::Extractable>>::import(&*seed)
                .await
                .unwrap()
                .did();
        let other: dialog_varsig::Did = "did:key:z6MkSpaceUnderTest".parse().unwrap();
        assert!(!custody_seed(&state, &other, SeedKind::Space, seed.clone()).await);

        assert!(custody_seed(&state, &subject, SeedKind::Space, seed).await);
        let held = dialog_repository::secrets::held_principal(
            state.profile.state(),
            &subject,
            &state.profile,
        )
        .await
        .unwrap()
        .expect("the space's key is held");
        assert_eq!(held.kind, SeedKind::Space.held());
        assert_eq!(held.to, state.profile.authority().await.unwrap());

        service.stop().await.unwrap();
        discard(state, &ready.key);
    }

    /// The sweep describes this device's own link in the account space,
    /// so its row is where every device's list reads — including a list
    /// rendered on this device before anything else replicates.
    #[cfg(not(target_arch = "wasm32"))]
    #[dialog_common::test]
    async fn it_describes_this_device_on_the_account_sweep() {
        let (state, service, _root, _remote) = ready_account_state(None).await;
        assert_eq!(
            ensure_account_state(&state).await,
            AccountStateStatus::Ready
        );
        let ready = require_ready_account_state(&state).await.unwrap();

        let branch = state
            .reactor
            .profile_repository()
            .branch(&state.active_branch)
            .acquire(&state.operator)
            .await
            .expect("account branch opens");
        let links = tonk_schema::device_link::device_links(branch.handle(), &state.operator)
            .await
            .expect("device-link query runs");
        assert_eq!(links.len(), 1, "exactly this device's row: {links:?}");
        assert_eq!(
            links[0].1,
            state.profile.did().to_string(),
            "the row names this device"
        );

        service.stop().await.unwrap();
        discard(state, &ready.key);
    }

    /// A space delegation retained into the account space becomes
    /// `dialog.ucan/*` facts there — the whole point of the account being the
    /// durable home of delegations, since a device regains access by pulling
    /// them rather than by fetching an artifact.
    #[cfg(not(target_arch = "wasm32"))]
    #[dialog_common::test]
    async fn it_retains_a_space_delegation_into_the_account_space() {
        use dialog_ucan_core::DelegationBuilder;
        use dialog_ucan_core::subject::Subject as UcanSubject;
        use dialog_varsig::Principal as _;

        let (state, service, _root, _remote) = ready_account_state(None).await;
        assert_eq!(
            ensure_account_state(&state).await,
            AccountStateStatus::Ready
        );
        let ready = require_ready_account_state(&state).await.unwrap();

        // A `space -> account-root` delegation, the shape space creation mints.
        let space = dialog_credentials::Ed25519Signer::import(&[7u8; 32])
            .await
            .unwrap();
        let subject = space.did();
        let root = super::super::identity::local_root(&state).await.unwrap();
        let delegation = DelegationBuilder::new()
            .issuer(dialog_credentials::Signer::from(space))
            .audience(&root.root_did)
            .subject(UcanSubject::Specific(subject.clone()))
            .command(vec![])
            .try_build()
            .await
            .unwrap();
        let chain = DelegationChain::new(delegation);

        assert!(
            retain_space_delegation(&state, &chain).await,
            "a ready account must retain the delegation"
        );
        assert!(
            proves_space_access(&state, &subject).await,
            "the retained delegation must prove access to the space it delegates"
        );

        // Content-addressed, so re-retaining the same chain commits nothing.
        assert!(
            !retain_space_delegation(&state, &chain).await,
            "re-retaining an identical chain must not write again"
        );

        service.stop().await.unwrap();
        discard(state, &ready.key);
    }

    /// Whether the account branch's retained delegations prove the local root
    /// may act on `subject`.
    ///
    /// Asserts through dialog's own reader rather than by inspecting
    /// `dialog.ucan/*` rows: proving is what these facts EXIST for, so a
    /// passing proof is the claim that matters, and it cannot pass on facts
    /// whose envelope does not back them.
    #[cfg(not(target_arch = "wasm32"))]
    async fn proves_space_access(state: &TonkState, subject: &dialog_varsig::Did) -> bool {
        use dialog_ucan::{Parameters, Scope};
        use dialog_ucan_core::command::Command;
        use dialog_ucan_core::subject::Subject as UcanSubject;

        let root = super::super::identity::local_root(state).await.unwrap();
        let branch = state
            .reactor
            .profile_repository()
            .branch(&state.active_branch)
            .acquire(&state.operator)
            .await
            .unwrap();
        branch
            .handle()
            .delegations()
            .prove(
                root.root_did.clone(),
                Scope {
                    subject: UcanSubject::Specific(subject.clone()),
                    command: Command::parse("/").unwrap(),
                    parameters: Parameters::default(),
                },
            )
            .perform(&state.operator)
            .await
            .is_ok()
    }

    /// The ledger read grant a registration receipt carries is retained
    /// as a delegation, not kept as the hex string it travelled as.
    ///
    /// The service mints `ledger -> account` for `/use/get` and names it
    /// in the receipt. Retaining is what makes it usable and what makes
    /// it reach a second device: dialog decomposes the proof onto its
    /// own entity on the account branch, so the authority syncs as facts
    /// rather than sitting in a blob this device alone can read.
    #[cfg(not(target_arch = "wasm32"))]
    #[dialog_common::test]
    async fn it_retains_the_ledger_read_grant_a_receipt_carries() {
        use dialog_ucan::{Parameters, Scope};
        use dialog_ucan_core::DelegationBuilder;
        use dialog_ucan_core::command::Command;
        use dialog_ucan_core::subject::Subject as UcanSubject;
        use dialog_varsig::Principal as _;

        let (state, service, _root, _remote) = ready_account_state(None).await;
        assert_eq!(
            ensure_account_state(&state).await,
            AccountStateStatus::Ready
        );
        let ready = require_ready_account_state(&state).await.unwrap();
        let root = super::super::identity::local_root(&state).await.unwrap();

        // The shape `Registration::ledger` mints: the ledger space
        // grants the account every read over itself, and nothing else.
        let ledger = dialog_credentials::Ed25519Signer::import(&[11u8; 32])
            .await
            .unwrap();
        let subject = ledger.did();
        let delegation = DelegationBuilder::new()
            .issuer(dialog_credentials::Signer::from(ledger))
            .audience(&root.root_did)
            .subject(UcanSubject::Specific(subject.clone()))
            .command(vec!["use".to_string(), "get".to_string()])
            .try_build()
            .await
            .unwrap();
        let read_hex = hex::encode(
            dialog_ucan_core::DelegationChain::new(delegation)
                .to_bytes()
                .unwrap(),
        );

        let receipt = tonk_account::customer::Receipt {
            customer: root.root_did.clone(),
            status: tonk_account::customer::CustomerStatus::Active,
            provider: None,
            ledger: Some(tonk_account::customer::Ledger {
                did: subject.clone(),
                read_hex,
            }),
        };
        super::super::customer::retain_ledger(&state, &receipt).await;

        let branch = state
            .reactor
            .profile_repository()
            .branch(&state.active_branch)
            .acquire(&state.operator)
            .await
            .unwrap();
        let proven = branch
            .handle()
            .delegations()
            .prove(
                root.root_did.clone(),
                Scope {
                    subject: UcanSubject::Specific(subject.clone()),
                    command: Command::parse("/use/get").unwrap(),
                    parameters: Parameters::default(),
                },
            )
            .perform(&state.operator)
            .await;
        assert!(
            proven.is_ok(),
            "the retained ledger grant must prove the account may read it"
        );

        // A receipt naming no ledger leaves the account branch alone
        // rather than failing: every enrollment receipt predating the
        // field is one.
        let bare = tonk_account::customer::Receipt {
            customer: root.root_did.clone(),
            status: tonk_account::customer::CustomerStatus::Active,
            provider: None,
            ledger: None,
        };
        super::super::customer::retain_ledger(&state, &bare).await;

        service.stop().await.unwrap();
        discard(state, &ready.key);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[dialog_common::test]
    async fn it_seeds_nothing_when_the_local_root_has_no_passkey_metadata() {
        let (state, service, _root, _remote) = ready_account_state(None).await;

        assert_eq!(
            ensure_account_state(&state).await,
            AccountStateStatus::Ready
        );
        let ready = require_ready_account_state(&state).await.unwrap();
        assert!(
            recorded_passkey_facts(&state, &ready).await.is_empty(),
            "a device that only evaluated an existing passkey has nothing to record"
        );

        service.stop().await.unwrap();
        discard(state, &ready.key);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[dialog_common::test]
    async fn it_mounts_hydrates_and_keeps_readiness_offline() {
        let (state, service, root, _remote) = ready_account_state(None).await;

        let renamed = rename_display_name(&state, "linked-name")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(renamed.name, "linked-name");

        assert_eq!(
            ensure_account_state(&state).await,
            AccountStateStatus::Ready
        );
        let ready = require_ready_account_state(&state).await.unwrap();
        assert_eq!(ready.subject, root.did());
        assert!(
            !state.reactor.repos().read().contains_key(&ready.key),
            "the account key routes the sweep; no repository — and no \
             database — exists behind it",
        );

        let initialized = initialize_display_name(&state).await.unwrap();
        assert_eq!(
            initialized.name, "linked-name",
            "initialization must not overwrite an existing account fact"
        );
        let account = state
            .reactor
            .profile_repository()
            .branch(&state.active_branch)
            .acquire(&state.operator)
            .await
            .unwrap();
        let names: Vec<tonk_schema::AccountDisplayName> = account
            .handle()
            .query()
            .select(Query::<tonk_schema::AccountDisplayName> {
                this: Term::from(ready.subject.this()),
                name: Term::var("name"),
            })
            .perform(&state.operator)
            .try_vec()
            .await
            .unwrap();
        assert_eq!(names[0].name.0, "linked-name");

        service.stop().await.unwrap();
        assert_eq!(
            ensure_account_state(&state).await,
            AccountStateStatus::Ready
        );

        discard(state, &ready.key);
    }

    /// Move `branch`'s upstream to the next format level, as a newer version
    /// of tonk does: the head it holds, signed again at that level.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) async fn move_upstream(
        tonk: &TonkState,
        branch: &dialog_repository::Branch,
    ) -> dialog_repository::Revision {
        use dialog_capability::identity::{Fields, READS_UP_TO};

        let remote = open_upstream(tonk, branch).await;
        let mut head = remote
            .fetch()
            .perform(&tonk.operator)
            .await
            .unwrap()
            .expect("the upstream has a head");
        head.format = Fields::at_level(READS_UP_TO + 1);
        head.signature = dialog_effects::authority::Attest::new(head.payload())
            .perform(&tonk.operator)
            .await
            .unwrap();
        remote
            .publish(head.clone())
            .perform(&tonk.operator)
            .await
            .unwrap();
        head
    }

    #[cfg(not(target_arch = "wasm32"))]
    async fn open_upstream(
        tonk: &TonkState,
        branch: &dialog_repository::Branch,
    ) -> dialog_repository::ConnectedBranch {
        let Some(Upstream::Remote { remote, .. }) = tonk_account::peer::upstream(branch) else {
            panic!("the branch follows no remote");
        };
        remote
            .branch(tonk_account::MAIN_BRANCH)
            .open()
            .perform(&tonk.operator)
            .await
            .unwrap()
    }

    /// A device that signs in to an account a newer version of tonk moved
    /// keeps its own library: the home page is drawn from it, and nothing
    /// would bring it back before the update. The account is held.
    #[cfg(not(target_arch = "wasm32"))]
    #[dialog_common::test]
    async fn it_keeps_its_own_library_when_a_newer_version_moved_the_account() {
        use crate::router::repository::{ProfileLibraryOutcome, reconcile_profile_library};

        let (first, _service, root, remote) = ready_account_state(None).await;
        let (_, swept) = ensure_account_state_swept(&first).await;
        swept.expect("the first device publishes the account");
        let account = first
            .reactor
            .profile_repository()
            .branch(&first.active_branch)
            .acquire(&first.operator)
            .await
            .unwrap();
        move_upstream(&first, account.handle()).await;

        let second = device_on(&root, &remote, None).await;
        reconcile_profile_library(&second)
            .await
            .expect("the device's own library stands");

        assert_eq!(
            ensure_account_state(&second).await,
            AccountStateStatus::Unhydrated
        );
        assert!(second.sync_queue.is_account_held());
        assert_eq!(
            reconcile_profile_library(&second).await.unwrap(),
            ProfileLibraryOutcome::Unchanged,
            "the library was not withdrawn"
        );
    }

    /// A trial leaves an account of an earlier release.
    #[cfg(not(target_arch = "wasm32"))]
    #[dialog_common::test]
    async fn a_trial_leaves_an_account_of_an_earlier_release() {
        leaves_an_earlier_account(dialog_reactor::trial::Build::Trial).await;
    }

    /// A release leaves it until its person asks, and takes it in then.
    #[cfg(not(target_arch = "wasm32"))]
    #[dialog_common::test]
    async fn a_release_asks_before_it_takes_an_account_of_an_earlier_release() {
        leaves_an_earlier_account(dialog_reactor::trial::Build::Release).await;
    }

    /// Nothing is taken in of an account an earlier release wrote: this
    /// device's own profile stands, so its worker starts again, and nothing is
    /// pushed there, neither by a sweep nor on the way out.
    #[cfg(not(target_arch = "wasm32"))]
    async fn leaves_an_earlier_account(build: dialog_reactor::trial::Build) {
        use dialog_query::{Output as _, Query, Term};
        use dialog_reactor::trial::{Build, helpers::as_of};
        use tonk_schema::{ProfileName, prelude::DidExt as _};

        let _build = as_of(build);
        let (first, service, root, remote) = ready_account_state(None).await;
        let profile = first.reactor.profile_repository();
        let branch = profile.branch(&first.active_branch);
        let account = branch.acquire(&first.operator).await.unwrap();
        let name = ProfileName::new(first.profile.did().this(), "there".to_string());
        let named = profile.branch(&first.active_branch).transaction();
        let named = named.assert(name).commit().perform(&first.operator).await;
        named.expect("the first device writes to the account");
        let (_, swept) = ensure_account_state_swept(&first).await;
        swept.expect("the first device publishes the account");
        let upstream = open_upstream(&first, account.handle()).await;
        let head = upstream.fetch().perform(&first.operator).await.unwrap();
        let mut head = head.expect("the account has a head");
        head.format = dialog_capability::identity::Fields::at_level(0);
        head.signature = dialog_effects::authority::Attest::new(head.payload())
            .perform(&first.operator)
            .await
            .unwrap();
        // Dialog publishes no such head itself.
        let connection = upstream.repository().connection(&first.operator);
        let publish = upstream.upstream().publish(head);
        publish.perform(&connection).await.unwrap();
        let stored = service.address.stored().await.unwrap();

        // Signing out before anything has looked at the account: this device
        // doesn't follow it yet.
        let left = device_on(&root, &remote, None).await;
        let refused = pull_and_push_account_main(&left).await.unwrap_err();
        assert!(refused.contains("has no upstream"), "{refused}");
        assert_eq!(service.address.stored().await.unwrap(), stored);

        let second = device_on(&root, &remote, None).await;
        let main = second
            .reactor
            .profile_repository()
            .branch(&second.active_branch)
            .acquire(&second.operator)
            .await
            .unwrap();
        let installed = async || {
            let installed = dialog_reactor::installs::installed(main.handle(), &second.operator);
            let installed = installed.await.expect("its installs");
            let seeds = installed.iter().map(|one| one.seed.to_string());
            seeds.collect::<Vec<_>>()
        };
        let library = installed().await;
        assert!(!library.is_empty(), "this device has its own library");
        // The first look links the account here, and the next changes nothing.
        let mut linked = None;
        for _ in 0..2 {
            assert_eq!(
                ensure_account_state(&second).await,
                AccountStateStatus::Unhydrated
            );
            assert!(second.sync_queue.is_account_earlier());
            assert!(!second.sync_queue.is_account_held(), "no update helps");
            let now = main.handle().revision();
            assert_eq!(linked.get_or_insert_with(|| now.clone()), &now);
            let every = Query::<ProfileName> {
                this: Term::var("this"),
                name: Term::var("name"),
            };
            let query = main.handle().query();
            let names = query.select(every).perform(&second.operator);
            let names = names.try_vec().await.unwrap();
            assert!(names.iter().all(|name| name.name.0 != "there"), "{names:?}");
            assert_eq!(installed().await, library, "nothing was withdrawn");
            assert!(!adopt_account_access(&second).await);
            for refused in [
                push_account_main(&second).await.unwrap_err(),
                pull_and_push_account_main(&second).await.unwrap_err(),
            ] {
                assert!(refused.contains("an earlier tonk wrote this"), "{refused}");
            }
        }
        let pending = main.handle().needs_migration(&second.operator).await;
        assert!(!pending.unwrap(), "the worker starts on it again");
        assert_eq!(service.address.stored().await.unwrap(), stored);

        let asks = super::asks_for_account(&second, main.handle());
        assert_eq!(asks, build == Build::Release);
        if !asks {
            return;
        }
        let taken = super::take_asked_account(&second, main.handle()).await;
        taken.expect("its person asked for it");
        assert!(!super::asks_for_account(&second, main.handle()));
        let every = Query::<ProfileName> {
            this: Term::var("this"),
            name: Term::var("name"),
        };
        let query = main.handle().query();
        let names = query.select(every).perform(&second.operator);
        let names = names.try_vec().await.unwrap();
        assert!(names.iter().any(|name| name.name.0 == "there"), "{names:?}");
    }

    /// Two devices of an account that an earlier release left move it once: the
    /// one that comes second takes what the first sent. So what a person takes
    /// back on the first after that is gone on both (dialog-db#2657).
    #[cfg(not(target_arch = "wasm32"))]
    #[dialog_common::test]
    async fn it_moves_an_account_once_for_two_devices() {
        use dialog_query::{Output as _, Query, Term};
        use tonk_schema::{ProfileName, prelude::DidExt as _};

        let (first, service, root, remote) = ready_account_state(None).await;
        let name = ProfileName::new(first.profile.did().this(), "there".to_string());
        let account = |tonk: &TonkState| {
            let tonk = tonk.clone();
            async move {
                let profile = tonk.reactor.profile_repository();
                let branch = profile.branch(&tonk.active_branch);
                branch.acquire(&tonk.operator).await.expect("it opens")
            }
        };
        ensure_account_state_swept(&first).await.1.expect("sent");
        let second = device_on(&root, &remote, None).await;
        ensure_account_state_swept(&second).await.1.expect("joined");
        ensure_account_state_swept(&first).await.1.expect("level");
        // The first writes last: it signs the head again below.
        let profile = first.reactor.profile_repository();
        let write = profile.branch(&first.active_branch).transaction();
        let write = write.assert(name.clone()).commit().perform(&first.operator);
        write.await.expect("the first device writes to the account");
        // Without what says that it is of this release: with that it would be
        // laid out anew alone, and nothing sent.
        let (here, there) = (account(&first).await, account(&second).await);
        let disowned = tonk_migration::helpers::disown(here.handle(), &first.operator);
        disowned.await.expect("nothing says which release wrote it");
        push_account_main(&first).await.expect("sent");
        let pull = there.handle().pull(dialog_repository::Download::Everything);
        pull.perform(&second.operator).await.expect("pulled");
        let disowned = tonk_migration::helpers::disown(there.handle(), &second.operator);
        disowned.await.expect("nor on the second");
        let head = here.handle().revision().expect("a head");
        assert_eq!(there.handle().revision().as_ref(), Some(&head));

        // As an earlier release left it, on the server and on both.
        let upstream = open_upstream(&first, here.handle()).await;
        let mut head = upstream
            .fetch()
            .perform(&first.operator)
            .await
            .unwrap()
            .expect("the account has a head");
        head.format = dialog_capability::identity::Fields::at_level(0);
        head.signature = dialog_effects::authority::Attest::new(head.payload())
            .perform(&first.operator)
            .await
            .unwrap();
        let connection = upstream.repository().connection(&first.operator);
        let publish = upstream.upstream().publish(head.clone());
        publish.perform(&connection).await.unwrap();
        for (tonk, session) in [(&first, &here), (&second, &there)] {
            let reset = session.handle().reset(head.clone());
            reset.perform(&tonk.operator).await.unwrap();
            let earlier = session.handle().needs_migration(&tonk.operator).await;
            assert!(earlier.unwrap(), "an earlier release wrote it");
        }

        let opens = async |tonk: &TonkState| {
            let branch = tonk.reactor.profile_repository();
            let branch = branch.branch(&tonk.active_branch);
            crate::router::query::migrate_while_opening(tonk, branch).await
        };
        for session in [&here, &there] {
            crate::router::library::convert(session.handle());
        }
        opens(&first).await.expect("the first moves it");
        let moved = here.handle().revision();
        assert_ne!(moved.as_ref(), Some(&head));
        let sent = upstream.fetch().perform(&first.operator).await.unwrap();
        assert_eq!(sent, moved, "the server has the move as the device has it");
        let write = profile.branch(&first.active_branch).transaction();
        let write = write.retract(name).commit().perform(&first.operator);
        write.await.expect("the first device takes it back");
        push_account_main(&first).await.expect("sent");

        opens(&second).await.expect("the second takes it");
        assert_eq!(there.handle().revision(), here.handle().revision());
        for (tonk, session) in [(&first, &here), (&second, &there)] {
            let every = Query::<ProfileName> {
                this: Term::var("this"),
                name: Term::var("name"),
            };
            let query = session.handle().query();
            let names = query.select(every).perform(&tonk.operator);
            let names = names.try_vec().await.unwrap();
            assert!(names.iter().all(|name| name.name.0 != "there"), "{names:?}");
        }
        service.stop().await.unwrap();
    }

    /// A push does not replace a head this version cannot read.
    #[cfg(not(target_arch = "wasm32"))]
    #[dialog_common::test]
    async fn it_does_not_push_over_an_account_a_newer_version_moved() {
        use tonk_schema::prelude::DidExt as _;

        let (home, _service, _root, _remote) = ready_account_state(None).await;
        let (_, swept) = ensure_account_state_swept(&home).await;
        swept.expect("the account is published");
        let account = home
            .reactor
            .profile_repository()
            .branch(&home.active_branch)
            .acquire(&home.operator)
            .await
            .unwrap();
        let moved = move_upstream(&home, account.handle()).await;

        home.reactor
            .profile_repository()
            .branch(&home.active_branch)
            .transaction()
            .assert(tonk_schema::ProfileName::new(
                home.profile.did().this(),
                "kept here".to_string(),
            ))
            .commit()
            .perform(&home.operator)
            .await
            .expect("a change is still kept here");
        let refused = push_account_main(&home).await.unwrap_err();
        assert!(tonk_worker_api::says_newer_format(&refused), "{refused}");
        assert!(home.sync_queue.is_account_held());
        // The sweep leaves a held account alone, so it has nothing to retry.
        let _ = ensure_account_state_swept(&home).await;

        let upstream = open_upstream(&home, account.handle()).await;
        let stands = upstream.fetch().perform(&home.operator).await;
        let level = moved.format.level().unwrap();
        assert!(
            matches!(
                stands,
                Err(dialog_repository::FetchRemoteBranchError::Fact(
                    dialog_corpus::DialogCorpusError::NewerFormat { level: found, .. }
                )) if found == level
            ),
            "the newer head stands: {stands:?}"
        );
    }

    #[cfg(not(target_arch = "wasm32"))]
    /// The profile's library as an earlier release had it: with more in it.
    async fn stale_profile_library() -> String {
        let current = crate::router::library::document(crate::router::library::PROFILE);
        let more = "(concept :demo/stale :the xyz.test/stale :as text)";
        format!("{}\n{more}\n", current.await.unwrap())
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[dialog_common::test]
    async fn profile_library_reconciles_during_initial_account_hydration() {
        let (state, service, _root, _remote) = linked_account_state(None, false).await;
        crate::router::repository::reconcile_profile_library_from(
            &state,
            stale_profile_library().await,
        )
        .await
        .expect("the historical profile installs");

        service
            .address
            .confirm_email("worker-account-state@example.com")
            .await
            .unwrap();
        let (status, swept) = ensure_account_state_swept(&state).await;
        assert_eq!(status, AccountStateStatus::Ready);
        swept.expect("hydration, reconciliation, and push all succeed");
        assert_eq!(
            crate::router::repository::reconcile_profile_library(&state)
                .await
                .expect("the installed library validates"),
            crate::router::repository::ProfileLibraryOutcome::Unchanged,
            "the hydration sweep already repaired the stale library"
        );

        let ready = require_ready_account_state(&state).await.unwrap();
        service.stop().await.unwrap();
        discard(state, &ready.key);
    }

    /// A device withdraws its own library installation ahead of a first
    /// contact with an account that has content: every claim the install
    /// asserted and its records go in one local commit, read from local
    /// facts and the device's own changelog, so the merge that follows
    /// carries none of it. A second withdrawal finds nothing, and the
    /// reconcile afterwards installs afresh rather than reporting an
    /// installed library it no longer has.
    #[cfg(not(target_arch = "wasm32"))]
    #[dialog_common::test]
    async fn profile_library_is_withdrawn_before_first_contact() {
        use crate::router::repository::{
            ProfileLibraryOutcome, reconcile_profile_library, reconcile_profile_library_from,
            retract_local_profile_library,
        };

        let (state, service, _root, _remote) = linked_account_state(None, false).await;
        reconcile_profile_library_from(&state, stale_profile_library().await)
            .await
            .expect("the historical profile installs");

        let withdrawn = retract_local_profile_library(&state)
            .await
            .expect("the local installation withdraws");
        assert_eq!(withdrawn.installations, 1, "one recorded installation");
        assert!(
            withdrawn.claims > 2,
            "the install's assertions and its two records: {withdrawn:?}"
        );

        let again = retract_local_profile_library(&state)
            .await
            .expect("a second withdrawal is a no-op");
        assert_eq!(again.installations, 0);
        assert_eq!(again.claims, 0);

        assert_eq!(
            reconcile_profile_library(&state)
                .await
                .expect("the shipped library installs on a bare branch"),
            ProfileLibraryOutcome::Installed,
            "nothing of the withdrawn installation is left to repair"
        );

        service.stop().await.unwrap();
        let key = super::super::identity::local_root(&state)
            .await
            .map(|root| root.root_did.repo_key().to_owned())
            .unwrap_or_default();
        discard(state, &key);
    }

    /// A device signing in to an account that has content withdraws its
    /// own library, then pulls the account's (BUG-351). A page that was
    /// already reading profile main is never sent the branch between the
    /// two: its route table never empties, and the home route it was
    /// showing stays. Before, the withdrawal reached every reader at
    /// once, and a page re-rendering during the pull drew the site with
    /// no view and no route to stamp, as a notation dump.
    // Storybook LIFE-31: profile main never reaches a page without its library.
    #[cfg(not(target_arch = "wasm32"))]
    #[dialog_common::test]
    async fn a_first_contact_never_sends_profile_main_without_its_library() {
        // The first device publishes the account, its library included.
        let (first, service, root, remote) = ready_account_state(None).await;
        let (status, swept) = ensure_account_state_swept(&first).await;
        assert_eq!(status, AccountStateStatus::Ready);
        swept.expect("the first device hydrates and publishes");

        // The second has its own library and has never seen the account.
        let second = device_on(&root, &remote, None).await;
        let paths = serde_json::json!({
            "predicate": { "with": {
                "path": { "the": "router.dialog/path", "cardinality": "many" }
            } },
            "terms": {
                "this": { "?": { "name": "this" } },
                "path": { "?": { "name": "path" } }
            }
        });
        let paths: tonk_schema::query::Query = serde_json::from_value(paths).unwrap();
        let mut routes = second
            .reactor
            .profile_repository()
            .branch(&second.active_branch)
            .subscribe(paths.into_concept_query().unwrap())
            .perform(&second.operator)
            .await
            .expect("a page reads the paths");
        second.reactor.run_scheduled_polls(&second.operator).await;

        let mut held: Vec<serde_json::Value> = Vec::new();
        let mut frames = 0;
        let mut apply = |frame: &[u8], held: &mut Vec<serde_json::Value>| {
            let frame: serde_json::Value = serde_json::from_slice(frame).unwrap();
            let rows = |key: &str| frame[key].as_array().cloned().unwrap_or_default();
            match frame["kind"].as_str() {
                Some("snapshot") => *held = rows("conclusions"),
                Some("delta") => {
                    for row in rows("retracted") {
                        if let Some(at) = held.iter().position(|kept| *kept == row) {
                            held.remove(at);
                        }
                    }
                    held.extend(rows("asserted"));
                }
                other => panic!("an unexpected frame {other:?}: {frame}"),
            }
            frames += 1;
            let home = held.iter().any(|row| row["this"] == "tonk/hub:");
            assert!(
                home,
                "frame {frames} left profile main without its home page \
                 ({} paths): {frame}",
                held.len()
            );
        };
        let first_frame = routes.recv().await.expect("the routes' snapshot");
        apply(&first_frame, &mut held);
        let before = held.len();

        // Every request a page makes ends by settling the branches it
        // touched, and a page keeps making them while the pull runs, so
        // whatever profile main holds between two network round trips is
        // what its readers are sent. Settle the same way while the sweep
        // runs, reading what each settle delivers.
        let swept = std::cell::Cell::new(None);
        let sweep = async {
            swept.set(Some(ensure_account_state_swept(&second).await));
        };
        let page = async {
            loop {
                second.reactor.run_scheduled_polls(&second.operator).await;
                while let Ok(frame) = routes.try_recv() {
                    apply(&frame, &mut held);
                }
                let done = swept.take();
                let finished = done.is_some();
                swept.set(done);
                if finished {
                    break;
                }
                let _ = crate::r#async::sleep(web_time::Duration::from_millis(1)).await;
            }
        };
        futures_util::future::join(sweep, page).await;
        let (status, swept) = swept.take().expect("the sweep ran");
        assert_eq!(status, AccountStateStatus::Ready);
        swept.expect("the first contact hydrates the second device");
        second.reactor.run_scheduled_polls(&second.operator).await;
        while let Ok(frame) = routes.try_recv() {
            apply(&frame, &mut held);
        }
        assert_eq!(
            held.len(),
            before,
            "the account's library routes what the device's did"
        );

        let ready = require_ready_account_state(&second).await.unwrap();
        service.stop().await.unwrap();
        discard(second, &ready.key);
        discard(first, &ready.key);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[dialog_common::test]
    async fn profile_library_reconciles_a_ready_account_pull_and_settles() {
        let (state, service, _root, _remote) = ready_account_state(None).await;
        assert_eq!(
            ensure_account_state(&state).await,
            AccountStateStatus::Ready
        );
        let ready = require_ready_account_state(&state).await.unwrap();

        crate::router::repository::reconcile_profile_library_from(
            &state,
            stale_profile_library().await,
        )
        .await
        .expect("the historical profile installs");
        push_account_main(&state)
            .await
            .expect("the stale account head publishes");

        let (status, swept) = ensure_account_state_swept(&state).await;
        assert_eq!(status, AccountStateStatus::Ready);
        swept.expect("ready pull, reconciliation, and push succeed");
        assert_eq!(
            crate::router::repository::reconcile_profile_library(&state)
                .await
                .expect("the installed library validates"),
            crate::router::repository::ProfileLibraryOutcome::Unchanged,
            "the ready sweep already repaired the stale library"
        );
        let branch = state
            .reactor
            .profile_repository()
            .branch(&state.active_branch)
            .acquire(&state.operator)
            .await
            .unwrap();
        let repaired = branch.handle().revision();

        let (status, swept) = ensure_account_state_swept(&state).await;
        assert_eq!(status, AccountStateStatus::Ready);
        swept.expect("unchanged ready sweep succeeds");
        assert_eq!(
            branch.handle().revision(),
            repaired,
            "an unchanged sweep performs no profile-library write"
        );

        service.stop().await.unwrap();
        discard(state, &ready.key);
    }

    mod observing_registration {
        use super::super::observed_status;
        use dialog_capability::access::{AuthorizeError, Recourse};
        use tonk_account::customer::CustomerStatus;

        fn declined(recourse: Recourse) -> AuthorizeError {
            AuthorizeError::Declined {
                recourse,
                reason: "the subject's own registration awaits email activation".into(),
            }
        }

        /// Activation is the refusal clearing, which is the whole reason
        /// nothing polls: the sync that was being refused starts working
        /// and that IS the signal.
        #[dialog_common::test]
        fn it_reads_a_served_push_as_activation_when_one_was_pending() {
            assert_eq!(
                observed_status(None, true),
                Some(CustomerStatus::Active),
                "a push that succeeds after a wait means the email was confirmed"
            );
        }

        /// A push succeeds constantly for accounts that never registered
        /// anything. Writing `Active` from those would invent a
        /// registration and, worse, tell the UI an unregistered account
        /// syncs.
        #[dialog_common::test]
        fn it_reads_nothing_from_a_push_that_was_never_being_refused() {
            assert_eq!(observed_status(None, false), None);
        }

        /// Both directions, not only the clearing one. An account
        /// suspended after it was active is refused where it used to be
        /// served, and a status that only moved forward would leave
        /// every device believing it still syncs.
        #[dialog_common::test]
        fn it_reads_a_refusal_in_either_direction() {
            assert_eq!(
                observed_status(Some(&declined(Recourse::Retry)), false),
                Some(CustomerStatus::Registered)
            );
            assert_eq!(
                observed_status(Some(&declined(Recourse::None)), true),
                Some(CustomerStatus::Suspended)
            );
        }

        /// A refusal about the proof says nothing about registration.
        /// Recording one would overwrite a real status with a guess
        /// drawn from an unrelated failure.
        #[dialog_common::test]
        fn it_reads_nothing_from_a_refusal_about_the_proof() {
            for unrelated in [
                AuthorizeError::Revoked {
                    subject: "did:key:z6MkrCD1csqtgdj8sRHYRPGLYcMFXAoDhkgvHNq2FML2xqCX"
                        .parse()
                        .expect("a valid did"),
                    certificate: None,
                    revocation: None,
                },
                AuthorizeError::Expired {
                    expiration: 1,
                    at: 2,
                },
                AuthorizeError::Unavailable {
                    detail: "offline".into(),
                },
            ] {
                assert_eq!(
                    observed_status(Some(&unrelated), true),
                    None,
                    "{unrelated} must not be read as a registration state"
                );
            }
        }
    }
}
