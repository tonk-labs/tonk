//! Sync routes for push/pull operations with upstream.
//!
//! These endpoints allow synchronizing a branch with its upstream remote.
//! Each response carries the local branch revision before and after the
//! operation so the UI can render a diff (or detect "nothing changed").
//!
//! Pull/push run through the reactor's chain so a successful pull
//! re-polls every subscription on the branch (push doesn't change
//! local state, so it doesn't re-poll).

use std::collections::HashMap;

use ::axum::{Json, extract::Path, extract::State};
use dialog_capability::access::{AuthorizeError, Recourse};
pub(crate) use dialog_reactor::refusal::{authorization_reason, rejection_reason};
use dialog_repository::{PublishError, PullError, Revision};
use serde::Deserialize;
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
use tokio::sync::oneshot;
use tonk_common::log;
use tonk_handler_macros::wasm_compat;
use tonk_schema::SyncState;
use tonk_worker_api::SyncDisposition;
pub use tonk_worker_api::{SyncResponse, SyncStatusResponse};
use tonk_worker_api::{compare_heads, is_newer_format};

use super::{AppState, BranchConfiguration};
use crate::TonkWorkerError;
use crate::broadcast::{Notification, broadcast};

/// Announce on the branch's broadcast channel that its head may have
/// moved, so subscribed UIs refresh their revision and sync-state
/// badges without a full refetch. The channel mirrors the endpoint
/// path ("channel name == endpoint path"). A `None` revision (branch
/// with no commits) is skipped — there's nothing to announce.
///
/// Posted after a *successful* pull/push/sync. A push leaves the
/// local head where it was, so its announcement carries the unchanged
/// revision; listeners still re-read the read-only sync status, which
/// is what actually flips (e.g. `ahead` → `synced`).
fn announce_head(repo: &str, branch: &str, revision: Option<Revision>) {
    if let Some(revision) = revision {
        broadcast(
            &format!("/api/repository/{repo}/branch/{branch}"),
            &Notification {
                branch: branch.to_string(),
                revision,
            },
        );
    }
}

/// Publish the live sync `status` to the SPACE branch's OVERLAY, keyed on
/// the fixed `state:here` entity (`Replica::SYNC_STATE_HERE`).
///
/// The status is a transient observation (idle / pending / offline / local),
/// so it goes to the overlay — never persisted, never replicated — and folds
/// into the chip's `:tonk/sync` subscription. A well-known singleton entity
/// (like `tonk:join/status`); one space is in scope per page, so the chip
/// needs no replica entity.
///
/// It lives on the SPACE branch (the one the page is showing), not the
/// profile meta branch: a sealed-guest chip can only reach the branch the
/// `<tonk-portal>` is mounted under (the bridge annotates the outer
/// `<tonk-repository name={space}>` context), so the overlay must be where
/// the chip already queries. Overlay-only: no commit.
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
async fn publish_sync_status(
    tonk: &crate::worker::TonkState,
    repo: &str,
    branch: &str,
    state: SyncState,
) {
    publish_sync_status_attr(
        tonk,
        repo,
        branch,
        tonk_schema::Replica::sync_status_attr(state),
    )
    .await;
}

/// Stamp a specific `tonk/sync` `status` value into the `state:here` overlay
/// (e.g. `offline` on a fetch failure, where there is no `SyncState` to map).
pub async fn publish_sync_status_attr(
    tonk: &crate::worker::TonkState,
    repo: &str,
    branch: &str,
    status: tonk_schema::domain::sync::Status,
) {
    use std::sync::Arc;
    use tonk_schema::{Replica, ReplicaSyncStatus};

    let Ok(entity) = Replica::SYNC_STATE_HERE.parse() else {
        return;
    };
    let stamp = ReplicaSyncStatus::new(entity, status);

    let session = match tonk
        .reactor
        .repository(repo)
        .branch(branch)
        .acquire(&tonk.operator)
        .await
    {
        Ok(session) => session,
        Err(e) => {
            log!("publish_sync_status: failed to acquire {repo}/{branch}: {e}");
            return;
        }
    };
    // `status` is a cardinality-one attribute, so asserting supersedes the
    // prior value at `state:here` rather than accumulating — the chip's fold
    // always sees exactly the latest status.
    session.state.assert_overlay(stamp);
    tonk.reactor.schedule_poll(Arc::clone(&session.state));
    tonk.reactor.run_scheduled_polls(&tonk.operator).await;
}

/// Stamp `sync:paused` into the `state:here` overlay so the chip reflects a
/// just-paused replica without waiting for a status sweep (which a paused
/// replica skips). Called by the pause-sync command handler after it commits
/// the durable preference.
pub async fn publish_paused_status(tonk: &crate::worker::TonkState, repo: &str, branch: &str) {
    let space = tonk.reactor.repository(repo);
    let session = space.branch(branch).acquire(&tonk.operator).await;
    let status = match session.is_ok_and(|session| session.state.keeps_late()) {
        true => tonk_schema::Replica::paused_late_status(),
        false => tonk_schema::Replica::paused_status(),
    };
    publish_sync_status_attr(tonk, repo, branch, status).await;
}

/// Stamp the self-identity overlay (`state:self`) on a space branch so
/// the topbar chip can render the member's sigil + name without seeing
/// the profile branch. Overlay-only — never committed, never replicated.
pub async fn publish_self_identity(tonk: &crate::worker::TonkState, repo: &str, branch: &str) {
    use tonk_schema::{ProfileIdentity, Replica, prelude::DidExt as _};

    let Ok(entity) = Replica::SELF_STATE_HERE.parse() else {
        return;
    };
    let did = tonk.profile.did().this();
    let name = crate::router::profile_name::resolve_display_name(tonk).await;
    let stamp = ProfileIdentity::new(entity, did, name);

    let session = match tonk
        .reactor
        .repository(repo)
        .branch(branch)
        .acquire(&tonk.operator)
        .await
    {
        Ok(session) => session,
        Err(e) => {
            log!("publish_self_identity: failed to acquire {repo}/{branch}: {e}");
            return;
        }
    };
    session.state.assert_overlay(stamp);
    tonk.reactor
        .schedule_poll(std::sync::Arc::clone(&session.state));
    tonk.reactor.run_scheduled_polls(&tonk.operator).await;
}

/// Whether auto-sync is enabled for `repo`'s content branch: reads the durable
/// boolean [`ReplicaSyncEnabled`](tonk_schema::ReplicaSyncEnabled) preference
/// keyed on this device's replica entity, on the space content branch. An
/// absent fact means "never paused" → enabled, so a fresh replica syncs by
/// default.
///
/// The gate the service worker's background sweep and the in-page coordinator
/// both consult before pulling/pushing. Keyed on the replica entity (derived
/// from `(profile, subject)`) rather than the `state:here` singleton, so the
/// preference is this device's own.
pub async fn is_sync_enabled(tonk: &crate::worker::TonkState, repo: &str, branch: &str) -> bool {
    use dialog_query::{Output as _, Query, Term};
    use tonk_schema::{Replica, ReplicaSyncEnabled};

    let session = match tonk
        .reactor
        .repository(repo)
        .branch(branch)
        .acquire(&tonk.operator)
        .await
    {
        Ok(session) => session,
        Err(e) => {
            log!("is_sync_enabled: failed to acquire {repo}/{branch}: {e}");
            return true;
        }
    };

    // The replica key: the branch handle knows its own subject DID, so derive
    // the replica entity from `(profile, subject)` straight off the session.
    let replica = Replica::new(tonk.profile.did(), session.handle().of().clone())
        .this()
        .clone();

    let enabled: Vec<ReplicaSyncEnabled> = session
        .handle()
        .query()
        .select(Query::<ReplicaSyncEnabled> {
            this: Term::from(replica),
            enabled: Term::var("enabled"),
        })
        .perform(&tonk.operator)
        .try_vec()
        .await
        .unwrap_or_default();

    // Paused only when a fact explicitly says `enabled = false`; absent →
    // enabled.
    !enabled.iter().any(|fact| !fact.enabled.0)
}

/// Re-classify `repo`/`branch` against a fresh upstream fetch and publish the
/// settled `tonk/sync` status to the chip's overlay (`synced` / `syncing…` via
/// `ahead`/`behind`/`diverged` / `offline`). This is the settle step a sync run
/// owes the chip: the `sync` op flips to `pending` at the start but must
/// publish the resolved state when it finishes, or the chip stays `syncing…`
/// forever (the regression after the in-page status controller was removed).
///
/// Honors the pause preference (a replica paused mid-sync keeps `paused`) and
/// treats an unreachable remote as `offline` rather than clobbering with a
/// stale reading. A branch with no upstream publishes `offline` (nothing to
/// sync against). Best-effort: a failure to acquire/fetch is logged, not
/// surfaced — the caller's sync result already carried the real outcome.
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
async fn publish_settled_status(
    tonk: &crate::worker::TonkState,
    repo: &str,
    branch: &str,
    observed: Option<Option<Revision>>,
) {
    let account = super::account_state::is_account_key(tonk, repo).await;
    // A user space paused mid-sync keeps `paused`. Account-system replicas
    // ignore user pause preferences and always remain in the sync population.
    if !account && !is_sync_enabled(tonk, repo, branch).await {
        publish_paused_status(tonk, repo, branch).await;
        return;
    }

    let session = match tonk
        .reactor
        .repository(repo)
        .branch(branch)
        .acquire(&tonk.operator)
        .await
    {
        Ok(session) => session,
        Err(e) => {
            log!("publish_settled_status: failed to acquire {repo}/{branch}: {e}");
            return;
        }
    };
    let handle = session.handle();
    let local = handle.revision();

    if tonk_account::peer::upstream(handle).is_none() {
        publish_sync_status(tonk, repo, branch, SyncState::NoUpstream).await;
        return;
    }

    // The caller usually knows where upstream stands: a push that
    // landed says so in its answer, and re-reading the cell to colour a
    // chip is a round trip that learns nothing. Only a caller with
    // nothing to hand fetches.
    let remote = match observed {
        Some(remote) => remote,
        None => match handle.fetch().perform(&tonk.operator).await {
            Ok(fetched) => fetched
                .into_iter()
                .next()
                .and_then(|fetched| fetched.revision),
            Err(e) => {
                log!("publish_settled_status: fetch {repo}/{branch} failed: {e}");
                // An unserved subject is not offline: the service answered,
                // and said no. Settle on `local` — the same status the
                // failure path stamps — or the chip would flap between the
                // two on every sweep.
                let status = match classified_service_failure(&e) {
                    Some(TonkWorkerError::Upstream {
                        code: Some(code), ..
                    }) if code == "NOT_PROVISIONED" => tonk_schema::Replica::local_status(),
                    Some(error) if is_newer_format_failure(&error) => {
                        tonk_schema::Replica::outdated_status()
                    }
                    _ => tonk_schema::Replica::offline_status(),
                };
                publish_sync_status_attr(tonk, repo, branch, status).await;
                return;
            }
        },
    };

    let state = match compare(handle, local.as_ref(), remote.as_ref(), tonk).await {
        Ok(comparison) => SyncState::from(comparison),
        Err(error) => {
            publish_failure_status(tonk, repo, branch, &error).await;
            return;
        }
    };
    // Re-check pause: it could have landed during the (awaiting) fetch.
    if is_sync_enabled(tonk, repo, branch).await {
        publish_sync_status(tonk, repo, branch, state).await;
    } else {
        publish_paused_status(tonk, repo, branch).await;
    }
}

/// How many times a `/sync` pull refreshes-and-retries when a concurrent
/// commit advances the branch head mid-merge. Each retry reuses the blocks the
/// prior attempt already fetched, so this only re-runs the cheap merge+CAS, not
/// the network pull. A small bound: in practice one local writer races at a
/// time, so a single retry settles it; the extra attempts guard against a burst
/// of commits.
const SYNC_RETRY_LIMIT: usize = 4;

/// Admission window for retrying known publication conflicts. An in-flight
/// push/pull keeps its normal I/O deadline and can finish after this window;
/// this is not a cancellation deadline for an uncertain publication.
const PUBLICATION_RETRY_WINDOW: web_time::Duration = web_time::Duration::from_secs(30);

struct PublicationRetry {
    started: web_time::Instant,
    conflicts: u32,
}

impl PublicationRetry {
    fn new() -> Self {
        Self {
            started: web_time::Instant::now(),
            conflicts: 0,
        }
    }

    fn delay(&mut self) -> Option<web_time::Duration> {
        let remaining = PUBLICATION_RETRY_WINDOW.checked_sub(self.started.elapsed())?;
        if remaining < web_time::Duration::from_millis(1) {
            return None;
        }
        // Yield to a finite competing burst; jitter avoids writers repeatedly
        // colliding in step. Cap the delay so a quiet upstream settles promptly.
        let ceiling = (25_u64 << self.conflicts.min(6)).min(1_000);
        let floor = ceiling / 2;
        let delay = floor + rand::random::<u64>() % (ceiling - floor + 1);
        self.conflicts = self.conflicts.saturating_add(1);
        Some(web_time::Duration::from_millis(delay).min(remaining))
    }

    fn admits_retry(&self) -> bool {
        self.started.elapsed() < PUBLICATION_RETRY_WINDOW
    }

    async fn wait(&mut self) -> bool {
        let Some(delay) = self.delay() else {
            return false;
        };
        crate::sleep(delay).await.is_ok() && self.admits_retry()
    }
}

/// Whether `error` is a push refused because upstream moved under us.
///
/// Two shapes, one meaning. A push that confirms upstream first is
/// refused by the fast-forward check; one that acts on what the pull
/// already read is refused by the conditional head write, after the
/// novelty shipped. Both say another writer got there first, and both
/// converge the same way: the next sweep pulls, then pushes.
fn is_upstream_moved(error: &crate::reactor::ReactorError) -> bool {
    matches!(error, crate::reactor::ReactorError::Push(push) if is_push_out_of_date(push))
}

/// Whether a push was refused because upstream holds a head it has not
/// merged: pulling that head and pushing again is the recovery.
pub(crate) fn is_push_out_of_date(error: &dialog_repository::PushError) -> bool {
    matches!(
        error,
        dialog_repository::PushError::NonFastForward { .. }
            | dialog_repository::PushError::PublishRemoteBranch(
                dialog_repository::PublishRemoteBranchError::Publish(
                    PublishError::VersionMismatch { .. }
                )
            )
    )
}

/// Whether `error` is a push refused by a head write that said where
/// upstream stands: dialog records that head before answering, so a pull
/// can merge it without asking the remote again.
fn is_recorded_conflict(error: &crate::reactor::ReactorError) -> bool {
    matches!(
        error,
        crate::reactor::ReactorError::Push(dialog_repository::PushError::NonFastForward {
            actual: Some(_),
            ..
        })
    )
}

/// Whether `error` is the typed "branch head moved under us" mismatch raised
/// when a concurrent commit advances the local head during pull.
fn is_head_moved(error: &crate::reactor::ReactorError) -> bool {
    matches!(
        error,
        crate::reactor::ReactorError::Pull(PullError::Publish(
            PublishError::VersionMismatch { .. }
        ))
    )
}

/// The code of a sync or a join refused because a newer version of tonk
/// moved the space: only an update of the app helps.
pub(crate) const NEWER_FORMAT: &str = "NEWER_FORMAT";

fn newer_format_failure() -> TonkWorkerError {
    TonkWorkerError::Upstream {
        status: 426,
        code: Some(NEWER_FORMAT.to_string()),
        message: "this space was moved by a newer version of tonk; update the app to sync it"
            .to_string(),
    }
}

/// The space `repo` is on this device in the newer format, so nothing of it
/// can be read: its pages are asked for the update.
pub(crate) fn newer_format_here(repo: &str) -> TonkWorkerError {
    super::navigate::notify_outdated(Some(repo), false);
    newer_format_failure()
}

fn is_newer_format_failure(error: &TonkWorkerError) -> bool {
    matches!(error, TonkWorkerError::Upstream { code: Some(code), .. } if code == NEWER_FORMAT)
}

/// Remember what a pull, push or sync of `branch` said of this version of
/// tonk: one it is too old for is not tried again in the background, and one
/// that went through is.
async fn note_version<T>(
    state: &AppState,
    params: &SyncPath,
    result: &Result<T, TonkWorkerError>,
    completed: impl FnOnce(&T) -> bool,
) {
    let tonk = state.read().await.clone();
    match result {
        Err(error) if is_newer_format_failure(error) => {
            tonk.sync_queue.hold(&params.repo, &params.branch);
            let arrived = super::repository::has_arrived(&tonk, &params.repo).await;
            super::navigate::notify_outdated(Some(&params.repo), arrived);
        }
        Ok(answer) if completed(answer) => {
            tonk.sync_queue.release(&params.repo, &params.branch);
        }
        _ => {}
    }
}

fn completed(response: &Json<SyncResponse>) -> bool {
    matches!(response.0.disposition, SyncDisposition::Completed)
}

fn classified_service_failure(
    error: &(dyn std::error::Error + 'static),
) -> Option<TonkWorkerError> {
    if is_newer_format(error) {
        return Some(newer_format_failure());
    }
    if let Some(authorization) = authorization_reason(error) {
        return Some(match authorization {
            AuthorizeError::Revoked { .. } => TonkWorkerError::Upstream {
                status: 403,
                code: Some("CREDENTIAL_REVOKED".to_string()),
                message: "remote access has been revoked".to_string(),
            },
            AuthorizeError::Unavailable { .. } | AuthorizeError::UnavailableProof { .. } => {
                TonkWorkerError::Upstream {
                    status: 503,
                    code: Some("SYNC_UNAVAILABLE".to_string()),
                    message: "synchronization is temporarily unavailable".to_string(),
                }
            }
            // The gate's own policy refusal. Retry means the condition
            // clears by itself (an activation email waiting to be
            // opened), so it reads as ordinary unavailability. None
            // means the service stopped serving this subject — nothing
            // this client can wait out — which is what lets the sync
            // engine return the space to local-only.
            AuthorizeError::Declined { recourse, .. } => match recourse {
                Recourse::Retry => TonkWorkerError::Upstream {
                    status: 503,
                    code: Some("SYNC_UNAVAILABLE".to_string()),
                    message: "synchronization is temporarily unavailable".to_string(),
                },
                Recourse::None => TonkWorkerError::Upstream {
                    status: 403,
                    code: Some("NOT_PROVISIONED".to_string()),
                    message: "the service no longer serves this space".to_string(),
                },
            },
            // No chain this peer holds reaches the space: an access
            // decision, as a revoked grant is once its holder has dropped
            // the revoked chain, not a failure of the service.
            AuthorizeError::UnprovenSubject { .. } => TonkWorkerError::Upstream {
                status: 403,
                code: Some("ACCESS_DENIED".to_string()),
                message: "no access to this space".to_string(),
            },
            _ => TonkWorkerError::Upstream {
                status: 502,
                code: Some("UPSTREAM_ERROR".to_string()),
                message: "the upstream service could not complete synchronization".to_string(),
            },
        });
    }
    let rejection = rejection_reason(error)?;
    Some(if rejection.is_transient() {
        TonkWorkerError::Upstream {
            status: 503,
            code: Some("SYNC_UNAVAILABLE".to_string()),
            message: "synchronization is temporarily unavailable".to_string(),
        }
    } else {
        TonkWorkerError::Upstream {
            status: 502,
            code: Some("UPSTREAM_ERROR".to_string()),
            message: "the upstream service could not complete synchronization".to_string(),
        }
    })
}

/// [`compare_heads`] for a status: a head whose context cannot be read
/// (its tree unreachable, its ancestry not local) is reported as
/// `Diverged`, the classifier's own answer for a head it cannot order,
/// rather than failing the status. A head a newer version of tonk wrote is
/// the exception: it is not diverged but unreadable here, and is an error.
async fn compare(
    branch: &dialog_repository::Branch,
    local: Option<&Revision>,
    remote: Option<&Revision>,
    tonk: &crate::worker::TonkState,
) -> Result<tonk_worker_api::Comparison, TonkWorkerError> {
    match compare_heads(branch, local, remote, &tonk.operator).await {
        Ok(comparison) => Ok(comparison),
        Err(e) if is_newer_format(&e) => Err(newer_format_failure()),
        Err(e) => {
            log!("sync status: cannot resolve a head's context, reporting diverged: {e}");
            Ok(tonk_worker_api::Comparison::Diverged)
        }
    }
}

/// How long a refusal for good is taken at its word. Access can be given back
/// where this device does not hear of it, by the space's service or another
/// member, so the same head is asked about again, at this pace.
const REFUSED_MS: f64 = 600_000.0;

/// Whether `error` refuses a sync until the space or this device's access to
/// it changes, so that the same head is refused again however often it is
/// sent. Connecting the space again, which provisions it, marks it.
fn is_refused_for_good(error: &TonkWorkerError) -> bool {
    let TonkWorkerError::Upstream {
        code: Some(code), ..
    } = error
    else {
        return false;
    };
    [
        "ACCESS_DENIED",
        "CREDENTIAL_REVOKED",
        "NOT_PROVISIONED",
        "EARLIER_RELEASE",
    ]
    .contains(&code.as_str())
}

/// Whether `error` is a pull or push refused because the upstream holds a
/// rival head: another replica writing with this branch's key built on
/// the same head and minted the same version over another tree
/// (dialog-db/dialog-db#705). Neither side can merge the other without
/// dropping a write, and dialog wrote nothing, so no pull-and-retry
/// recovers it: one key's writers must write one at a time.
fn is_rival_writer(error: &crate::reactor::ReactorError) -> bool {
    matches!(
        error,
        crate::reactor::ReactorError::Push(dialog_repository::PushError::WriterRacedItself { .. })
            | crate::reactor::ReactorError::Pull(PullError::WriterRacedItself { .. })
    )
}

fn sync_failure(error: &crate::reactor::ReactorError) -> TonkWorkerError {
    if is_rival_writer(error) {
        return TonkWorkerError::Upstream {
            status: 409,
            code: Some("SYNC_RIVAL_WRITER".to_string()),
            message: "another replica writing as this one minted the same version over \
                      another tree; one key must not write from two replicas at once"
                .to_string(),
        };
    }
    if is_head_moved(error) || is_upstream_moved(error) {
        return TonkWorkerError::Upstream {
            status: 409,
            code: Some("SYNC_CONFLICT".to_string()),
            message: "synchronization conflicted with another update".to_string(),
        };
    }
    if let crate::reactor::ReactorError::Held { .. } = error {
        return super::query::held(error);
    }
    if let Some(error) = classified_service_failure(error) {
        return error;
    }
    TonkWorkerError::Upstream {
        status: 503,
        code: Some("SYNC_UNAVAILABLE".to_string()),
        message: "synchronization is temporarily unavailable".to_string(),
    }
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
async fn publish_failure_status(
    tonk: &crate::worker::TonkState,
    repo: &str,
    branch: &str,
    error: &TonkWorkerError,
) {
    let status = match error {
        TonkWorkerError::Upstream {
            code: Some(code), ..
        } if code == NEWER_FORMAT => tonk_schema::Replica::outdated_status(),
        TonkWorkerError::Upstream {
            code: Some(code), ..
        } if code == "CREDENTIAL_REVOKED" => tonk_schema::Replica::revoked_status(),
        TonkWorkerError::Upstream {
            code: Some(code), ..
        } if code == "SYNC_CONFLICT" => tonk_schema::Replica::conflict_status(),
        TonkWorkerError::Upstream {
            code: Some(code), ..
        } if code == "NOT_PROVISIONED" => {
            // The service stopped serving this subject, and waiting will
            // not bring it back: drop the account-db provider record so
            // the directory reads the space as local-only again, and
            // stamp `local` — the status that drives the connect
            // affordance whose enable-sync is the re-provisioning path.
            forget_space_provider(tonk, repo, branch).await;
            tonk_schema::Replica::local_status()
        }
        _ => tonk_schema::Replica::unavailable_status(),
    };
    publish_sync_status_attr(tonk, repo, branch, status).await;
}

/// Retract the account-db [`SpaceProvider`](tonk_schema::SpaceProvider)
/// record for the subject `repo`/`branch` belongs to — the "update the
/// record" half of observing a deprovisioned space. Best-effort: a
/// record that outlives its provisioning only costs the next share one
/// refused mint.
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
async fn forget_space_provider(tonk: &crate::worker::TonkState, repo: &str, branch: &str) {
    let session = match tonk
        .reactor
        .repository(repo)
        .branch(branch)
        .acquire(&tonk.operator)
        .await
    {
        Ok(session) => session,
        Err(e) => {
            log!("forget_space_provider: failed to acquire {repo}/{branch}: {e}");
            return;
        }
    };
    let subject = session.handle().of().clone();
    super::customer::retract_space_provider(tonk, &subject).await;
}

/// Branch names in `branches` that have an upstream, sorted for a
/// stable sweep order. Branches without an upstream have nowhere to
/// sync to, so they're skipped. Shared with the in-page sweep so the
/// background `sync` event and the in-page polyfill pick exactly the
/// same branches.
pub fn branches_to_sync(branches: &HashMap<String, BranchConfiguration>) -> Vec<String> {
    let mut names: Vec<String> = branches
        .iter()
        .filter(|(_, config)| config.upstream.is_some())
        .map(|(name, _)| name.clone())
        .collect();
    names.sort();
    names
}

/// Stamp `sync:offline` at `state:here` on every open repository's upstream
/// branches, WITHOUT touching the network. The per-fetch drain calls this
/// instead of sweeping while the browser reports offline, so the chip/disc
/// reflect the disconnect — skipping silently left them frozen on the last
/// online status. Overlay-only and idempotent: a re-stamp of the same value
/// changes nothing, so subscribers see exactly one `offline` frame.
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
pub async fn mark_offline(state: &AppState) {
    let open: Vec<String> = {
        let tonk = state.read().await;
        tonk.reactor.spaces()
    };
    for repo in open {
        let info = match super::repository::get_repository(State(state.clone()), Path(repo.clone()))
            .await
        {
            Ok(Json(info)) => info,
            Err(_) => continue,
        };
        let tonk = state.read().await;
        for branch in branches_to_sync(&info.branch) {
            publish_sync_status_attr(
                &tonk,
                &repo,
                &branch,
                tonk_schema::Replica::offline_status(),
            )
            .await;
        }
    }
}

/// Sweep every upstream branch of `repo`, reusing the per-branch
/// [`sync`] route. This is what a durable background `sync` event runs
/// once it has parsed the repo out of its tag; it makes the same
/// branch selection ([`branches_to_sync`]) as the in-page sweep.
///
/// `Ok(())` means every selected branch reconciled, or there was
/// nothing to do. `Err` means at least one branch did not land — the
/// caller surfaces that as a rejected `sync` so the user agent retries
/// with backoff. An unknown repo is not an error: there is nothing to
/// retry, so it resolves as a no-op.
pub async fn sync_repository(state: &AppState, repo: &str) -> Result<(), String> {
    let account = {
        let tonk = state.read().await;
        super::account_state::is_account_key(&tonk, repo).await
    };
    if account {
        // The account repository's sweep is `ensure_account_state_swept` and
        // stops there: it mounts, hydrates when it must, then pulls, projects
        // and pushes. Falling through to the generic per-branch route below
        // would reconcile the same branch a second time every heartbeat, and
        // stamp status on a replica that has no chip to read it.
        let sweep = async {
            // A copy, not a guard: the sweep pulls and pushes.
            let tonk = state.read().await.clone();
            if switching_profiles(&tonk) {
                return None;
            }
            Some(super::account_state::ensure_account_state_swept(&tonk).await)
        };
        let Some(swept) = unless_swapped(state, sweep).await else {
            return Err("account sweep gave way to a profile switch".to_string());
        };
        let Some((status, swept)) = swept else {
            return Err("account sweep deferred: a profile switch is under way".to_string());
        };
        if status != tonk_account::AccountStateStatus::Ready {
            return Err("account repository remains unhydrated".to_string());
        }
        return swept;
    }

    // Honor the durable pause preference: a paused replica skips the whole
    // sweep (no pull, no push) until resumed. This is the gate localStorage
    // couldn't provide — the SW can read this branch fact. Keyed on the
    // content branch, where the chip writes the preference.
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    {
        let tonk = state.read().await;
        // The account repository returned above, so everything reaching here is
        // a user space with a pause preference a chip can have written.
        if !is_sync_enabled(&tonk, repo, "main").await {
            log!("background sync of '{repo}' skipped: paused");
            // Re-stamp `sync:paused` on the way out. The status lives in the
            // SW's in-memory overlay and is lost on reload / worker restart;
            // the durable `enabled=false` preference survives, but without
            // this the chip's `state:here` subscription comes back empty
            // (the sweep is the only thing that stamps status, and a paused
            // replica took the early return before ever stamping) — so a
            // paused space rendered as un-paused after every reload. The chip
            // reads `state:here` on the content branch (`main`);
            // `publish_paused_status` asserts the overlay and drains the poll.
            publish_paused_status(&tonk, repo, "main").await;
            return Ok(());
        }
    }

    let info = match super::repository::get_repository(State(state.clone()), Path(repo.to_string()))
        .await
    {
        Ok(Json(info)) => info,
        Err(e) => {
            log!("background sync: could not load '{repo}': {e}");
            return Ok(());
        }
    };

    let mut failed = false;
    for branch in branches_to_sync(&info.branch) {
        // This version of tonk cannot read what the remote holds, and no
        // later try will. The branch is not failed either: a failure is
        // retried. Say it again instead, to a page opened since, and to one
        // whose status said offline meanwhile.
        if hold_stands(state, repo, &branch).await {
            continue;
        }
        let params = SyncPath {
            repo: repo.to_string(),
            branch: branch.clone(),
        };
        // HTTP success now means reconciliation completed or was deliberately
        // skipped; operational failures are typed route errors.
        let synced = sync(State(state.clone()), Path(params)).await;
        if branch == "main" {
            let tonk = state.read().await.clone();
            let head = held_main(&tonk, repo).and_then(|main| main.branch.revision());
            let outcome = synced.as_ref().map(|_| ());
            tonk.sync_queue
                .note_refusal(repo, head, outcome, now_millis());
            if synced.is_ok() {
                tonk.sync_queue.went_through(repo);
            }
        }
        match synced {
            Ok(_) => {}
            Err(e) => {
                log!("background sync of {repo}/{branch} failed: {e}");
                failed = true;
            }
        }
    }

    if failed {
        Err(format!(
            "background sync of '{repo}' did not fully reconcile"
        ))
    } else {
        Ok(())
    }
}

/// Whether the background sync leaves `branch` alone because only an updated
/// tonk can sync it, restating so to the pages that show it. Offline there is
/// nothing to restate: the sync is let through to report that.
async fn hold_stands(state: &AppState, repo: &str, branch: &str) -> bool {
    let tonk = state.read().await.clone();
    if !tonk.sync_queue.is_held(repo, branch) {
        return false;
    }
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    if crate::worker::offline() {
        return false;
    }
    publish_sync_status_attr(&tonk, repo, branch, tonk_schema::Replica::outdated_status()).await;
    let arrived = super::repository::has_arrived(&tonk, repo).await;
    super::navigate::notify_outdated(Some(repo), arrived);
    true
}

/// Announces a profile swap to work that holds the state across remote IO.
///
/// A swap replaces the state under its write lock, which waits for every
/// read guard. A sync holds one across its pull and push, so a slow or
/// hung sync held a sign-out, or any profile switch, for as long as it
/// ran. That work runs [`unless_swapped`] instead, and gives its guard up
/// once a swap begins: the state it reconciles is being replaced, and the
/// same branch is reconciled again by whichever state next holds it.
///
/// It outlives the state, as the one drain at a time does (see
/// [`drain_sync`]), so that is held here too.
#[derive(Clone)]
pub(crate) struct ProfileSwaps {
    begun: std::sync::Arc<tokio::sync::watch::Sender<u64>>,
    draining: std::sync::Arc<tokio::sync::Mutex<()>>,
}

impl Default for ProfileSwaps {
    fn default() -> Self {
        Self {
            begun: std::sync::Arc::new(tokio::sync::watch::channel(0).0),
            draining: Default::default(),
        }
    }
}

impl ProfileSwaps {
    /// Tell the work running [`unless_swapped`] that a swap is waiting.
    pub(crate) fn begin(&self) {
        self.begun
            .send_modify(|swaps| *swaps = swaps.wrapping_add(1));
    }

    /// How many swaps have begun: a sweep that sees it move is working
    /// for a state that is gone, and stops rather than queue more for it.
    pub(crate) fn begun(&self) -> u64 {
        *self.begun.borrow()
    }
}

/// Run `work` unless a profile swap begins first, answering `None` then.
///
/// Dropping `work` releases whatever guard over the state it holds, so
/// the swap waits for no remote round trip. Work begun once the swap is
/// queued waits behind it, and so runs against the state that follows.
pub(crate) async fn unless_swapped<T>(
    state: &AppState,
    work: impl std::future::Future<Output = T>,
) -> Option<T> {
    use futures_util::future::{Either, select};

    let mut swaps = state.read().await.profile_swaps.begun.subscribe();
    let swapped = async move {
        // The sender lives as long as any state does; a closed channel
        // announces nothing, so the work runs to its end.
        if swaps.changed().await.is_err() {
            std::future::pending::<()>().await;
        }
    };
    match select(std::pin::pin!(work), std::pin::pin!(swapped)).await {
        Either::Left((done, _)) => Some(done),
        Either::Right(_) => None,
    }
}

/// Whether a profile switch (a sign-out, an added account) is under way.
///
/// A switch publishes the account branch itself on its way out, so an
/// account sweep started meanwhile pushes the same blocks at the same
/// time. One of the two head writes is then refused: a sign-out uploaded
/// 365 blocks in 19 s, was refused, and pulled and pushed again. The
/// sweep waits for the state that follows instead.
pub(crate) fn switching_profiles(tonk: &crate::worker::TonkState) -> bool {
    tonk.profile_transition.try_lock().is_err()
}

/// The error a remote operation answers with when a swap displaced it.
fn gave_way(operation: &str, params: &SyncPath) -> TonkWorkerError {
    log!(
        "{operation} of {}/{} gave way to a profile switch",
        params.repo,
        params.branch
    );
    TonkWorkerError::Conflict(format!(
        "{operation} of {}/{} gave way to a profile switch",
        params.repo, params.branch
    ))
}

/// Path parameters for sync endpoints.
#[derive(Clone, Debug, Deserialize)]
pub struct SyncPath {
    /// The repository name.
    pub repo: String,
    /// The branch name.
    pub branch: String,
}

/// Pull changes from the upstream remote.
#[wasm_compat]
pub async fn pull(
    State(state): State<AppState>,
    Path(params): Path<SyncPath>,
) -> Result<Json<SyncResponse>, TonkWorkerError> {
    let work = pull_now(state.clone(), params.clone());
    let pulled = unless_swapped(&state, work)
        .await
        .unwrap_or_else(|| Err(gave_way("pull", &params)));
    note_version(&state, &params, &pulled, completed).await;
    pulled
}

async fn pull_now(
    state: AppState,
    params: SyncPath,
) -> Result<Json<SyncResponse>, TonkWorkerError> {
    log!(
        "Pulling from upstream: repo={}, branch={}",
        params.repo,
        params.branch
    );

    // Before the copy below, because renewal replaces the operator, and before
    // the presign below, because a worker that has just restarted holds
    // guest chains addressed to an operator that no longer exists.
    ensure_session_authority(&state).await?;

    // A copy of the state, not a guard over it: what follows waits on the
    // remote, and a guard held across that would queue any writer behind
    // it, and every request after the writer.
    let tonk_state = state.read().await.clone();
    let gate = tonk_state.sync_queue.gate(&params.repo);
    let _passage = gate.read().await;

    let session = tonk_state
        .reactor
        .repository(&params.repo)
        .branch(&params.branch)
        .acquire(&tonk_state.operator)
        .await
        .map_err(|e| TonkWorkerError::NotFound(e.to_string()))?;

    let before = session.handle().revision();

    // A branch that tracks nothing has nothing to reconcile, which is a
    // configuration state rather than a failure — the same reading
    // [`sync`] and [`publish_settled_status`] give it. Without this the
    // pull reaches dialog, comes back `BranchHasNoUpstream`, and lands in
    // the catch-all as a 503 "temporarily unavailable", which is untrue:
    // nothing is going to become available until a remote is attached.
    if tonk_account::peer::upstream(session.handle()).is_none() {
        log!(
            "Pull skipped, no upstream: {}@{}",
            params.branch,
            params.repo
        );
        return Ok(Json(SyncResponse {
            success: true,
            disposition: SyncDisposition::Completed,
            before: before.clone(),
            after: before,
            error: None,
        }));
    }

    // A pull adopts the head and materializes nothing, except in the
    // profile's own repository, where the reactor downloads the
    // operational regions before the head moves: that branch holds the
    // delegations that authorize every on-demand read, and a head adopted
    // by reference names blocks only a proof through them could fetch.
    let hydrate = super::account_state::is_account_key(&tonk_state, &params.repo).await;
    let pulled = tonk_state
        .reactor
        .repository(&params.repo)
        .branch(&params.branch)
        .pull(dialog_repository::Download::MinimalRanges)
        .perform(&tonk_state.operator)
        .await;
    match pulled {
        Ok(after) => {
            log!("Pull succeeded: {}@{}", params.branch, params.repo);
            if hydrate
                && let Err(error) = super::account_state::converge_account_state(&tonk_state).await
            {
                log!("account-state convergence after pull failed: {error}");
            }
            // A pull that moved the head changed what every live view
            // over this branch shows; deliver it. Nothing else will — a
            // pull commits nothing locally, so no commit-time poll runs,
            // and a view left waiting repainted only on its next
            // unrelated poll (or a manual refresh).
            // A pull that brought nothing new counts too: a move that waited
            // for the server can be made now.
            migrate_adopted_head(&tonk_state, &params.repo, &params.branch).await;
            tell_of_later_library(&tonk_state, &params.repo, &params.branch).await;
            if after != before {
                let session = tonk_state
                    .reactor
                    .repository(&params.repo)
                    .branch(&params.branch)
                    .acquire(&tonk_state.operator)
                    .await;
                if let Ok(session) = session {
                    tonk_state
                        .reactor
                        .schedule_poll(std::sync::Arc::clone(&session.state));
                    tonk_state
                        .reactor
                        .run_scheduled_polls(&tonk_state.operator)
                        .await;
                }
            }
            announce_head(&params.repo, &params.branch, after.clone());
            Ok(Json(SyncResponse {
                success: true,
                disposition: SyncDisposition::Completed,
                before,
                after,
                error: None,
            }))
        }
        Err(e) => {
            log!("Pull failed: {}@{}: {e:?}", params.branch, params.repo);
            let error = sync_failure(&e);
            #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
            publish_failure_status(&tonk_state, &params.repo, &params.branch, &error).await;
            Err(error)
        }
    }
}

/// Move a head a pull just adopted to this release's layout before the
/// views over it are polled. The head an earlier release pushed, the
/// profile an account links for instance, is laid out the earlier way;
/// a view polled against it before the move reads definitions and rules
/// this release does not match and shows them missing until a later
/// commit or a newly opened query runs the move. Nothing to move, or a
/// move this process already ran, is one root read; a failure is logged
/// by the gate and the poll proceeds on what the earlier release left.
async fn migrate_adopted_head(tonk_state: &crate::worker::TonkState, repo: &str, branch: &str) {
    let _ = super::query::migrate_while_opening(
        tonk_state,
        tonk_state.reactor.repository(repo).branch(branch),
    )
    .await;
}

/// Say to the pages of a space, at each pull of its content, that a newer tonk
/// gave it its library (see [`super::repository::tell_of_later_library`]).
async fn tell_of_later_library(tonk_state: &crate::worker::TonkState, repo: &str, branch: &str) {
    if branch == super::repository::CONTENT_BRANCH
        && !super::account_state::is_account_key(tonk_state, repo).await
    {
        super::repository::tell_of_later_library(tonk_state, repo).await;
    }
}

/// Push local changes to the upstream remote.
#[wasm_compat]
pub async fn push(
    State(state): State<AppState>,
    Path(params): Path<SyncPath>,
) -> Result<Json<SyncResponse>, TonkWorkerError> {
    let work = push_now(state.clone(), params.clone());
    let pushed = unless_swapped(&state, work)
        .await
        .unwrap_or_else(|| Err(gave_way("push", &params)));
    // A push with nothing new to send succeeds without asking the remote, so
    // it says nothing about the format there.
    note_version(&state, &params, &pushed, |_| false).await;
    pushed
}

async fn push_now(
    state: AppState,
    params: SyncPath,
) -> Result<Json<SyncResponse>, TonkWorkerError> {
    log!(
        "Pushing to upstream: repo={}, branch={}",
        params.repo,
        params.branch
    );

    ensure_session_authority(&state).await?;

    // A copy of the state, not a guard over it: what follows waits on the
    // remote, and a guard held across that would queue any writer behind
    // it, and every request after the writer.
    let tonk_state = state.read().await.clone();
    let gate = tonk_state.sync_queue.gate(&params.repo);
    let _passage = gate.read().await;

    let session = tonk_state
        .reactor
        .repository(&params.repo)
        .branch(&params.branch)
        .acquire(&tonk_state.operator)
        .await
        .map_err(|e| TonkWorkerError::NotFound(e.to_string()))?;

    let before = session.handle().revision();

    // Publishing is a conditional write against the upstream head this
    // replica last saw, so any other writer landing first refuses it: a
    // second device, an agent, or this worker's own background sweep
    // pushing the same branch. Converge the way a sweep does — pull the
    // newer upstream into local, then publish the merge — rather than
    // reporting a conflict the caller can do nothing about but retry.
    let mut retry = PublicationRetry::new();
    let mut attempt = 0;
    loop {
        log!(
            "Push publication attempt {}: {}@{}",
            attempt + 1,
            params.branch,
            params.repo
        );
        let error = match tonk_state
            .reactor
            .repository(&params.repo)
            .branch(&params.branch)
            .push()
            .perform(&tonk_state.operator)
            .await
        {
            Ok(_) => {
                log!("Push succeeded: {}@{}", params.branch, params.repo);
                let after = session.handle().revision();
                announce_head(&params.repo, &params.branch, after.clone());
                return Ok(Json(SyncResponse {
                    success: true,
                    disposition: SyncDisposition::Completed,
                    before,
                    after,
                    error: None,
                }));
            }
            Err(e) if is_upstream_moved(&e) => {
                if !retry.wait().await {
                    log!(
                        "Push publication retry window exhausted after {} attempts: {}@{}",
                        attempt + 1,
                        params.branch,
                        params.repo
                    );
                    let error = sync_failure(&e);
                    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
                    publish_failure_status(&tonk_state, &params.repo, &params.branch, &error).await;
                    return Err(error);
                }
                attempt += 1;
                log!(
                    "Push raced an upstream update on {}@{} (attempt {attempt}); pulling",
                    params.branch,
                    params.repo
                );
                let head = session.handle().revision();
                match pull_through_moved_head(
                    &tonk_state,
                    &params.repo,
                    &params.branch,
                    &session,
                    false,
                )
                .await
                {
                    Ok(after) => {
                        if after.is_some() && after != head {
                            deliver_pulled_head(
                                &tonk_state,
                                &params.repo,
                                &params.branch,
                                &session,
                            )
                            .await;
                        }
                        // Reconciliation can itself spend the remaining
                        // window. Do not admit another conditional write then.
                        if retry.admits_retry() {
                            continue;
                        }
                        log!(
                            "Push publication retry window exhausted after reconciliation: {}@{}",
                            params.branch,
                            params.repo
                        );
                        sync_failure(&e)
                    }
                    Err(error) => {
                        log!(
                            "Push reconciliation failed after {} publication attempts: {}@{}",
                            attempt,
                            params.branch,
                            params.repo
                        );
                        error
                    }
                }
            }
            Err(e) => {
                log!("Push failed: {}@{}: {e:?}", params.branch, params.repo);
                sync_failure(&e)
            }
        };
        #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
        publish_failure_status(&tonk_state, &params.repo, &params.branch, &error).await;
        return Err(error);
    }
}

/// Classify a branch against its upstream without mutating local
/// state.
///
/// Reads the local head, fetches the upstream head read-only (no
/// merge, no push), and runs the shared classifier. A branch with
/// no upstream returns [`SyncState::NoUpstream`] rather than an
/// error, so the indicator has something to render for every
/// branch.
#[wasm_compat]
pub async fn sync_status(
    State(state): State<AppState>,
    Path(params): Path<SyncPath>,
) -> Result<Json<SyncStatusResponse>, TonkWorkerError> {
    let status = sync_status_now(state.clone(), params.clone()).await;
    note_version(&state, &params, &status, |_| false).await;
    status
}

async fn sync_status_now(
    state: AppState,
    params: SyncPath,
) -> Result<Json<SyncStatusResponse>, TonkWorkerError> {
    // Renewal first: it takes the write lock, so it cannot run under the
    // read lock this route then holds for its duration. The fetch below
    // presigns, so a lapsed or restarted-worker credential has to be
    // replaced before it, not by whichever drain happens to run next.
    ensure_session_authority(&state).await?;

    // Read-only: status acquires a branch and does a remote fetch but never
    // mutates `TonkState`. A read lock lets concurrent queries proceed instead
    // of blocking on the (network-bound) status request.
    // A copy, not a guard: the fetch below waits on the remote.
    let tonk_state = state.read().await.clone();

    // A status check fires whenever a space is opened, so this is the load-time
    // hook for the topbar identity chip: re-stamp the `state:self` overlay here,
    // before any sync-state branch returns, so a freshly opened space (even a
    // paused or upstream-less one) always carries the member's identity.
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    publish_self_identity(&tonk_state, &params.repo, &params.branch).await;

    // A paused replica reports `paused` and skips the upstream fetch — so a
    // status sweep can't clobber the chip's `paused` with a fresh `synced`/
    // `ahead` reading, and we don't hit the network while paused.
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    if !is_sync_enabled(&tonk_state, &params.repo, &params.branch).await {
        let local = tonk_state
            .reactor
            .repository(&params.repo)
            .branch(&params.branch)
            .acquire(&tonk_state.operator)
            .await
            .ok()
            .and_then(|session| session.handle().revision());
        publish_paused_status(&tonk_state, &params.repo, &params.branch).await;
        return Ok(Json(SyncStatusResponse {
            state: SyncState::NoUpstream,
            local,
            remote: None,
        }));
    }

    let session = tonk_state
        .reactor
        .repository(&params.repo)
        .branch(&params.branch)
        .acquire(&tonk_state.operator)
        .await
        .map_err(|e| TonkWorkerError::NotFound(e.to_string()))?;

    let handle = session.handle();
    let local = handle.revision();

    if tonk_account::peer::upstream(handle).is_none() {
        #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
        publish_sync_status(
            &tonk_state,
            &params.repo,
            &params.branch,
            SyncState::NoUpstream,
        )
        .await;
        return Ok(Json(SyncStatusResponse {
            state: SyncState::NoUpstream,
            local,
            remote: None,
        }));
    }

    let remote = match handle.fetch().perform(&tonk_state.operator).await {
        Ok(fetched) => fetched
            .into_iter()
            .next()
            .and_then(|fetched| fetched.revision),
        Err(e) => {
            let error = classified_service_failure(&e).unwrap_or(TonkWorkerError::Upstream {
                status: 503,
                code: Some("SYNC_UNAVAILABLE".to_string()),
                message: "synchronization is temporarily unavailable".to_string(),
            });
            #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
            publish_failure_status(&tonk_state, &params.repo, &params.branch, &error).await;
            return Err(error);
        }
    };

    let sync_state = match compare(handle, local.as_ref(), remote.as_ref(), &tonk_state).await {
        Ok(comparison) => SyncState::from(comparison),
        Err(error) => {
            #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
            publish_failure_status(&tonk_state, &params.repo, &params.branch, &error).await;
            return Err(error);
        }
    };
    // Publish the live status to the replica's `tonk/sync` overlay so the
    // chip's subscription reflects it — the same path the HTTP response
    // carries, now also a fact the UI can subscribe to.
    //
    // Re-check the pause preference first: the enabled check at the top of this
    // route was before the (awaiting) upstream fetch, so a pause could have
    // landed in between. Now that transactions interleave with sync, publishing
    // a settled `idle`/`local` here would clobber the `paused` the pause command
    // just set. If it became paused mid-fetch, keep `paused`.
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    if is_sync_enabled(&tonk_state, &params.repo, &params.branch).await {
        publish_sync_status(&tonk_state, &params.repo, &params.branch, sync_state).await;
    } else {
        publish_paused_status(&tonk_state, &params.repo, &params.branch).await;
    }
    Ok(Json(SyncStatusResponse {
        state: sync_state,
        local,
        remote,
    }))
}

/// Full sync: pull then push.
#[wasm_compat]
pub async fn sync(
    State(state): State<AppState>,
    Path(params): Path<SyncPath>,
) -> Result<Json<SyncResponse>, TonkWorkerError> {
    let work = sync_now(state.clone(), params.clone());
    let synced = unless_swapped(&state, work)
        .await
        .unwrap_or_else(|| Err(gave_way("sync", &params)));
    note_version(&state, &params, &synced, completed).await;
    synced
}

async fn sync_now(
    state: AppState,
    params: SyncPath,
) -> Result<Json<SyncResponse>, TonkWorkerError> {
    log!(
        "Syncing with upstream: repo={}, branch={}",
        params.repo,
        params.branch
    );

    // Don't touch the network while offline. This is the single chokepoint every
    // sync path flows through (the per-fetch drain, the self-scheduled loop,
    // `POST /api/sync`, an SSE reconnect), so gating here stops ALL of them from
    // hammering an unreachable upstream — an offline branch would otherwise
    // retry `handle.fetch()` on every tick, re-queue on failure, and retry
    // again. Stamp `offline` so the chip reflects the disconnect and report
    // success (nothing to reconcile until connectivity returns; any traffic or
    // the page's `online` event restarts real syncing).
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    if crate::worker::offline() {
        // Read lock — the overlay stamp goes through the reactor (its own
        // locks); a write lock here would block concurrent reads, same as
        // `mark_offline`, which stamps the identical status under `read()`.
        let tonk_state = state.read().await;
        publish_sync_status_attr(
            &tonk_state,
            &params.repo,
            &params.branch,
            tonk_schema::Replica::offline_status(),
        )
        .await;
        log!("sync of {}/{} skipped: offline", params.repo, params.branch);
        return Ok(Json(SyncResponse {
            success: true,
            disposition: SyncDisposition::Offline,
            before: None,
            after: None,
            error: None,
        }));
    }

    // Honor the durable pause preference at the single chokepoint every sync
    // path flows through (the in-page interval coordinator, the background
    // sweep, a manual sync all call `/sync`). A paused replica neither pulls
    // nor pushes; we re-stamp `paused` so a status check that raced doesn't
    // leave a stale `pending` on the chip, and report success (nothing to do).
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    {
        let tonk_state = state.read().await;
        if !super::account_state::is_account_key(&tonk_state, &params.repo).await
            && !is_sync_enabled(&tonk_state, &params.repo, &params.branch).await
        {
            publish_paused_status(&tonk_state, &params.repo, &params.branch).await;
            log!("sync of {}/{} skipped: paused", params.repo, params.branch);
            return Ok(Json(SyncResponse {
                success: true,
                disposition: SyncDisposition::Paused,
                before: None,
                after: None,
                error: None,
            }));
        }
    }

    // Overlay updates and polls use the reactor's own synchronization. Taking
    // an application write lock here would queue behind network-bound syncs
    // and prevent later local readers (including device approval) from running.
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    {
        let tonk_state = state.read().await;
        publish_sync_status_attr(
            &tonk_state,
            &params.repo,
            &params.branch,
            tonk_schema::Replica::pending_status(),
        )
        .await;
    }

    // Everything above this point is local — an offline or paused branch
    // returns without touching the network — so renewal waits until a
    // remote operation is actually going to happen. It has to happen
    // before the state is copied below, so the copy carries the renewed operator.
    ensure_session_authority(&state).await?;

    // A copy of the state, not a guard over it. Pull and push reach the
    // reactor and operator by shared reference, so they need no guard at
    // all, and one held across the round trips below queued any writer
    // behind the remote, and every request after the writer: one slow sync
    // froze the worker. A profile switch replaces the state this copy was
    // taken from; `unless_swapped` stops the sync then. A session renewal
    // replaces the operator; the one copied here stays valid until it
    // expires. Removing this space waits at its gate instead.
    //
    // A local commit can race the pull on the same branch. That's safe
    // since `tonk-2026-06-21`: `pull` publishes its merged head CAS'd
    // against the version it merged from, so a racing commit makes the
    // pull fail with a version mismatch instead of silently dropping the
    // commit. We recover here by refreshing the branch head and retrying;
    // the retry reuses the blocks the failed attempt already fetched.
    let tonk_state = state.read().await.clone();
    let gate = tonk_state.sync_queue.gate(&params.repo);
    let _passage = gate.read().await;

    let session = tonk_state
        .reactor
        .repository(&params.repo)
        .branch(&params.branch)
        .acquire(&tonk_state.operator)
        .await
        .map_err(|e| TonkWorkerError::NotFound(e.to_string()))?;

    let before = session.handle().revision();

    // A watched space is told each head its upstream moves to, and the
    // watch records it, so the pull merges that head rather than asking
    // the remote where it stands: a round trip on every sync, the one a
    // delivered head wakes included. A head the watch has not delivered
    // yet is not lost: the push below is refused for it, and pulls it.
    let assume_upstream = params.branch == "main" && tonk_state.sync_queue.is_watched(&params.repo);

    // Pull with bounded refresh-and-retry on a head that moved under us.
    let after_pull = match pull_through_moved_head(
        &tonk_state,
        &params.repo,
        &params.branch,
        &session,
        assume_upstream,
    )
    .await
    {
        Ok(after) => after,
        Err(error) => {
            #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
            publish_failure_status(&tonk_state, &params.repo, &params.branch, &error).await;
            return Err(error);
        }
    };
    // A pull that moved the head changed what every live view over this
    // branch shows; deliver it now rather than after the push settles —
    // a refused or empty push left views waiting on a repaint that only
    // a manual refresh provided.
    //
    // A head an earlier release wrote takes no push, so it moves first,
    // whether this pull brought it or it waited for the server until now.
    migrate_adopted_head(&tonk_state, &params.repo, &params.branch).await;
    tell_of_later_library(&tonk_state, &params.repo, &params.branch).await;
    if after_pull.is_some() && after_pull != before {
        deliver_pulled_head(&tonk_state, &params.repo, &params.branch, &session).await;
    }

    // Another writer landing first refuses the push. It is pulled and
    // pushed onto at once, rather than left for the drain to retry on its
    // own schedule, which held a change back for seconds at a time while
    // two devices took turns editing.
    let mut attempt = 0;
    let pushed = loop {
        let pushed = tonk_state
            .reactor
            .repository(&params.repo)
            .branch(&params.branch)
            // The pull above just settled this branch's upstream head, so
            // the push does not resolve it again. What that gives up is
            // early refusal when another writer moved upstream between
            // the two: the novelty ships first and the conditional head
            // write rejects it.
            .push()
            .assuming_upstream()
            .perform(&tonk_state.operator)
            .await;
        match pushed {
            Err(e) if is_upstream_moved(&e) && attempt + 1 < SYNC_RETRY_LIMIT => {
                attempt += 1;
                log!(
                    "Push raced an upstream update on {}@{} (attempt {attempt}); pulling",
                    params.branch,
                    params.repo
                );
                // A refusal that said where upstream stands recorded it,
                // so the first pull after it merges that head without
                // asking again. Only the first: dialog records a head only
                // when it is newer than the one recorded, so a refusal can
                // leave the record behind the remote, and a pull trusting
                // it again would merge nothing new and lose the same race
                // every time. Any later attempt asks the remote.
                let head = session.handle().revision();
                match pull_through_moved_head(
                    &tonk_state,
                    &params.repo,
                    &params.branch,
                    &session,
                    attempt == 1 && is_recorded_conflict(&e),
                )
                .await
                {
                    Ok(after) => {
                        if after.is_some() && after != head {
                            deliver_pulled_head(
                                &tonk_state,
                                &params.repo,
                                &params.branch,
                                &session,
                            )
                            .await;
                        }
                    }
                    Err(error) => {
                        #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
                        publish_failure_status(&tonk_state, &params.repo, &params.branch, &error)
                            .await;
                        return Err(error);
                    }
                }
            }
            pushed => break pushed,
        }
    };
    match pushed {
        Ok(pushed) => {
            log!("Push succeeded: {}@{}", params.branch, params.repo);
            let after = session.handle().revision();
            announce_head(&params.repo, &params.branch, after.clone());
            // Settle the chip: classify against the upstream and publish the
            // resolved status (e.g. `synced`), or it stays stuck on `pending`/
            // `syncing…` — the `sync` op only flipped it to `pending` at the
            // start. Done per-branch as this one finishes, so a slow branch
            // never pins another's chip. A push that landed answers with the
            // revision upstream now stands at, so the chip is coloured from
            // what the push already learned rather than from another read of
            // the same cell. `Ok(None)` means there was nothing to push, which
            // leaves upstream where the pull above saw it.
            #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
            publish_settled_status(&tonk_state, &params.repo, &params.branch, Some(pushed)).await;
            // Off the worker there is no chip to settle, so the revision
            // the push answered with has no reader.
            #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
            let _ = pushed;
            Ok(Json(SyncResponse {
                success: true,
                disposition: SyncDisposition::Completed,
                before,
                after,
                error: None,
            }))
        }
        Err(e) => {
            log!("Push failed: {}@{}: {e:?}", params.branch, params.repo);
            // Still settle the chip — a failed push leaves us `ahead`, not
            // `pending`; classify so the chip reflects reality. A push that
            // did not land says nothing about where upstream stands, so this
            // is the one caller that has to ask.
            #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
            publish_settled_status(&tonk_state, &params.repo, &params.branch, None).await;
            let _ = (before, after_pull);
            let error = sync_failure(&e);
            #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
            publish_failure_status(&tonk_state, &params.repo, &params.branch, &error).await;
            Err(error)
        }
    }
}

/// Pull `repo`/`branch` into `session`, refreshing and retrying when a
/// local commit advances the head mid-merge. With `assume_upstream`, the
/// pull merges the upstream head last recorded instead of asking the
/// remote for it.
///
/// Since `tonk-2026-06-21` a pull publishes its merged head CAS'd against
/// the version it merged from, so a racing commit fails the pull with a
/// version mismatch instead of silently dropping the commit. Each retry
/// reuses the blocks the failed attempt already fetched, so only the cheap
/// merge+CAS runs again. Authorization-bearing branches materialize their
/// operational regions and converge account state afterwards.
async fn pull_through_moved_head(
    tonk_state: &crate::worker::TonkState,
    repo: &str,
    branch: &str,
    session: &crate::reactor::BranchSession,
    assume_upstream: bool,
) -> Result<Option<Revision>, TonkWorkerError> {
    let hydrate = super::account_state::is_account_key(tonk_state, repo).await;
    for attempt in 0..SYNC_RETRY_LIMIT {
        // What the pull brings local before the head moves. The account
        // is read by authorization walks that cannot wait on the network,
        // so it takes its operational regions whole. A space takes the
        // ranges this device holds of it: what a page read or an edit
        // wrote from the device's own store, it reads and writes from it
        // after the pull too, and nothing the device never looked at is
        // paid for.
        let download = if hydrate {
            dialog_repository::Download::Operational
        } else {
            dialog_repository::Download::QueriedRanges
        };
        let pull = tonk_state
            .reactor
            .repository(repo)
            .branch(branch)
            .pull(download);
        let pull = if assume_upstream {
            pull.assuming_upstream()
        } else {
            pull
        };
        let pulled = pull.perform(&tonk_state.operator).await;
        match pulled {
            Ok(after) => {
                log!("Pull succeeded: {branch}@{repo}");
                if hydrate
                    && let Err(error) =
                        super::account_state::converge_account_state(tonk_state).await
                {
                    log!("account-state convergence after sync pull failed: {error}");
                }
                return Ok(after);
            }
            Err(e) if is_head_moved(&e) && attempt + 1 < SYNC_RETRY_LIMIT => {
                // A commit advanced the head while we merged. Refresh the
                // handle's view of it and retry from the now-current snapshot.
                log!(
                    "Pull raced a commit on {branch}@{repo} (attempt {}); refreshing",
                    attempt + 1
                );
                if let Err(refresh_err) = session.handle().refresh(&tonk_state.operator).await {
                    log!("refresh after raced pull failed: {refresh_err:?}");
                    return Err(TonkWorkerError::Internal(
                        "failed to refresh local branch after a concurrent update".to_string(),
                    ));
                }
            }
            Err(e) => {
                log!("Pull failed: {branch}@{repo}: {e:?}");
                return Err(sync_failure(&e));
            }
        }
    }
    unreachable!("the final attempt returns on every outcome")
}

/// Repaint every live view over a branch whose head a pull just moved.
/// Nothing else will: a pull commits nothing locally, so no commit-time
/// poll runs, and a waiting view repainted only on its next unrelated
/// poll (or a manual refresh).
async fn deliver_pulled_head(
    tonk_state: &crate::worker::TonkState,
    repo: &str,
    branch: &str,
    session: &crate::reactor::BranchSession,
) {
    migrate_adopted_head(tonk_state, repo, branch).await;
    tonk_state
        .reactor
        .schedule_poll(std::sync::Arc::clone(&session.state));
    tonk_state
        .reactor
        .run_scheduled_polls(&tonk_state.operator)
        .await;
}

/// A millisecond wall-clock stamp for sync-queue activity priority.
/// `Date.now()` in the SW event context; native has no clock dependency
/// (the stamp only orders sweeps, it never gates correctness), so 0 —
/// which also keeps native tests deterministic.
pub(crate) fn now_millis() -> f64 {
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    {
        js_sys::Date::now()
    }
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    {
        0.0
    }
}

/// The repositories owed a sync sweep, in two sets.
///
/// The service worker owns *what* needs syncing; the page only polls *when*
/// (`POST /api/sync`). A commit enqueues its repo in `dirty` (from the transact
/// handler, where the route is known); a successful drain clears it. A failed
/// sweep moves it to `retrying`. The pull side is not tracked — [`drain`] pulls
/// every currently-open repository so a read-only viewer receives upstream
/// edits without ever committing, so both sets are purely push-priority hints.
///
/// The split exists because the drain gate reads `dirty` (and only `dirty`) to
/// decide whether to bypass its quiet interval, and "this failed, try again"
/// must never be mistaken for "the user has un-pushed work". See
/// [`requeue`](Self::requeue).
///
/// Interior-mutable behind its own lock so enqueuing on commit doesn't contend
/// with the outer `TonkState` lock.
#[derive(Default)]
pub struct SyncQueue {
    /// Repo name → most recent commit instant (for activity priority).
    dirty: std::sync::Mutex<HashMap<String, f64>>,
    /// Repo name → instant its last sweep failed. Held apart from `dirty` on
    /// purpose: see [`requeue`](Self::requeue).
    retrying: std::sync::Mutex<HashMap<String, f64>>,
    /// Repo name → instant a watch of its upstream said the upstream moved.
    /// Held apart from `dirty`: another device's change is not this one's
    /// un-pushed work, so it does not lift the hidden-tab interval.
    moved: std::sync::Mutex<HashMap<String, f64>>,
    /// Repo name → whether the watch of its upstream is running (`true`) or
    /// only being begun (`false`). A watched repo is left out of the
    /// polling sweep: its watch says when it has something to pull.
    watching: std::sync::Mutex<HashMap<String, bool>>,
    /// Repo name → the wake of the loop that syncs it as it changes (see
    /// [`space_loop`]). A wake that comes while that loop syncs is kept
    /// for its next wait, so none is lost.
    loops: std::sync::Mutex<HashMap<String, std::sync::Arc<tokio::sync::Notify>>>,
    /// Whether a drain began a move of the account that is still under way
    /// (see [`move_account_first`]).
    account_moving: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// Woken when a repo with no loop yet is marked: the loop that begins
    /// space loops sleeps on it (see [`push_loops`]).
    wake: std::sync::Arc<tokio::sync::Notify>,
    /// Repo name → held while it syncs, by its loop and by a drain alike,
    /// so one repo never syncs twice at once.
    syncing: std::sync::Mutex<HashMap<String, std::sync::Arc<tokio::sync::Mutex<()>>>>,
    /// Repo → a gate every pull, push and sync of it passes through
    /// (shared), and that removing it closes (exclusive). A sync holds no
    /// guard over the state across its round trips, so this is what keeps
    /// one from writing into a space while the space is being deleted.
    gates: std::sync::Mutex<HashMap<String, std::sync::Arc<tokio::sync::RwLock<()>>>>,
    /// Repo and branch whose upstream a newer version of tonk moved to a
    /// format this one cannot read. The background sync leaves them alone
    /// for the life of this worker: the update replaces it, and the new
    /// one starts with none held and sends what was kept here.
    held: std::sync::Mutex<std::collections::HashSet<(String, String)>>,
    /// Repo → the head whose push was refused for good (see
    /// [`is_refused_for_good`]), and when. It counts as sent until the head
    /// changes, the space is joined again or [`REFUSED_MS`] have passed:
    /// asking sooner would be refused again. A mark is still synced, and the
    /// next worker asks once more.
    refused: std::sync::Mutex<HashMap<String, (Option<Revision>, f64)>>,
    /// Repo → how many syncs of it went through.
    synced: std::sync::Mutex<HashMap<String, u64>>,
    /// Repo → when a space of an earlier release may be looked at again to be
    /// fetched whole (see [`fetch_unmoved`]): never in this worker's life
    /// where it was, or where there was nothing to fetch.
    fetched: std::sync::Mutex<HashMap<String, f64>>,
    /// Whether [`fetch_unmoved`] is under way.
    fetching: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// The same of the account.
    account_held: std::sync::atomic::AtomicBool,
    /// Whether an earlier release wrote the account, which this trial leaves
    /// as it is ([`dialog_reactor::trial::takes`]).
    account_earlier: std::sync::atomic::AtomicBool,
}

impl SyncQueue {
    /// The gate of `repo`: shared by its syncs, closed by its removal.
    pub(crate) fn gate(&self, repo: &str) -> std::sync::Arc<tokio::sync::RwLock<()>> {
        let key = super::adopt::space_subject(repo)
            .map(|did| did.to_string())
            .unwrap_or_else(|| repo.to_owned());
        self.gates
            .lock()
            .map(|mut gates| gates.entry(key).or_default().clone())
            .unwrap_or_default()
    }

    /// Whether `repo` may be looked at now to be fetched whole.
    fn may_fetch(&self, repo: &str, now: f64) -> bool {
        let fetched = self.fetched.lock();
        fetched.is_ok_and(|fetched| fetched.get(repo).is_none_or(|again| *again <= now))
    }

    /// Leave `repo` alone until `again`.
    fn fetch_again(&self, repo: &str, again: f64) {
        if let Ok(mut fetched) = self.fetched.lock() {
            fetched.insert(repo.to_owned(), again);
        }
    }

    /// Leave `branch` of `repo` out of the background sync.
    pub(crate) fn hold(&self, repo: &str, branch: &str) {
        if let Ok(mut held) = self.held.lock() {
            held.insert((repo.to_owned(), branch.to_owned()));
        }
    }

    /// A sync of `branch` went through: take it up again.
    fn release(&self, repo: &str, branch: &str) {
        if let Ok(mut held) = self.held.lock() {
            held.remove(&(repo.to_owned(), branch.to_owned()));
        }
    }

    pub(crate) fn is_held(&self, repo: &str, branch: &str) -> bool {
        self.held
            .lock()
            .is_ok_and(|held| held.contains(&(repo.to_owned(), branch.to_owned())))
    }

    /// Remember how a sync of `repo` at `head` went.
    fn note_refusal(
        &self,
        repo: &str,
        head: Option<Revision>,
        synced: Result<(), &TonkWorkerError>,
        now: f64,
    ) {
        let Ok(mut refused) = self.refused.lock() else {
            return;
        };
        match synced {
            Err(error) if is_refused_for_good(error) => {
                refused.insert(repo.to_owned(), (head, now));
            }
            _ => {
                refused.remove(repo);
            }
        }
    }

    /// Whether the service refused `head` of `repo` for good, as far as is
    /// known at `now`.
    pub(super) fn is_refused(&self, repo: &str, head: Option<&Revision>, now: f64) -> bool {
        self.refused.lock().is_ok_and(|refused| {
            refused.get(repo).is_some_and(|(at, since)| {
                now - since < REFUSED_MS
                    && at.as_ref().map(|at| &at.tree) == head.map(|head| &head.tree)
            })
        })
    }

    /// This device was let in to `repo` anew: what it was refused before is
    /// sent again.
    pub(crate) fn readmit(&self, repo: &str) {
        if let Ok(mut refused) = self.refused.lock() {
            refused.remove(repo);
        }
    }

    /// Leave the account out of the background sync when `error` says a
    /// newer version of tonk moved it.
    pub(crate) fn hold_account_on(&self, error: &(dyn std::error::Error + 'static)) {
        if is_newer_format(error) {
            self.account_held
                .store(true, std::sync::atomic::Ordering::Relaxed);
            super::navigate::notify_outdated(None, true);
        }
    }

    /// Leave the account out of every sync: an earlier release wrote it, and
    /// nobody asked for its move.
    pub(crate) fn hold_earlier_account(&self) {
        self.account_earlier
            .store(true, std::sync::atomic::Ordering::Relaxed);
        super::navigate::notify_earlier_account();
    }

    /// Take the account in with the next sweep: its person asked for that.
    pub(crate) fn admit_earlier_account(&self) {
        self.account_earlier
            .store(false, std::sync::atomic::Ordering::Relaxed);
    }

    pub(crate) fn is_account_earlier(&self) -> bool {
        self.account_earlier
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    pub(crate) fn is_account_held(&self) -> bool {
        self.account_held.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Whether `repo` is waiting to sync.
    #[cfg(test)]
    pub fn is_dirty(&self, repo: &str) -> bool {
        self.dirty
            .lock()
            .is_ok_and(|dirty| dirty.contains_key(repo))
    }

    /// Record that `repo` has un-pushed local commits. `now` is a caller-
    /// supplied monotonic-ish timestamp (the SW stamps `Date.now()` at the
    /// event boundary — the reactor's deterministic paths can't read a clock).
    pub fn mark_dirty(&self, repo: &str, now: f64) {
        if let Ok(mut dirty) = self.dirty.lock() {
            dirty.insert(repo.to_owned(), now);
        }
        self.wake(repo);
    }

    /// Wake the loop of `repo`, or, when it has none yet, the loop that
    /// begins one.
    fn wake(&self, repo: &str) {
        let running = self
            .loops
            .lock()
            .ok()
            .and_then(|loops| loops.get(repo).cloned());
        match running {
            Some(wake) => wake.notify_one(),
            None => self.wake.notify_one(),
        }
    }

    /// What the loop that begins space loops waits on, held apart from the
    /// queue so waiting does not hold the state lock the queue lives behind.
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    pub(crate) fn waker(&self) -> std::sync::Arc<tokio::sync::Notify> {
        self.wake.clone()
    }

    /// The lock held while `repo` syncs.
    pub(crate) fn syncing(&self, repo: &str) -> std::sync::Arc<tokio::sync::Mutex<()>> {
        self.syncing
            .lock()
            .map(|mut syncing| syncing.entry(repo.to_owned()).or_default().clone())
            .unwrap_or_default()
    }

    /// How many syncs of `repo` this worker saw go through.
    pub(super) fn synced(&self, repo: &str) -> u64 {
        self.synced
            .lock()
            .map(|synced| synced.get(repo).copied().unwrap_or(0))
            .unwrap_or(0)
    }

    /// Count a sync of `repo` that went through.
    fn went_through(&self, repo: &str) {
        if let Ok(mut synced) = self.synced.lock() {
            *synced.entry(repo.to_owned()).or_default() += 1;
        }
    }

    /// Whether a sync of `repo` is under way.
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    pub(crate) fn is_syncing(&self, repo: &str) -> bool {
        self.syncing(repo).try_lock().is_err()
    }

    /// How many repos have un-pushed local commits waiting.
    ///
    /// Read by the drain gate: pending local work bypasses the quiet
    /// interval, so a tab the user just switched away from still pushes
    /// its last edit at the active cadence instead of sitting on it for a
    /// minute. The count (rather than a bare flag) is what the bypass log
    /// reports. Cheap on the idle path: an empty dirty set is a lock and a
    /// `len`, and a drain with nothing to push short-circuits before the
    /// network.
    ///
    /// Counts `dirty` only — a repo awaiting retry is NOT pending local work
    /// for this purpose. See [`requeue`](Self::requeue).
    pub fn dirty_count(&self) -> usize {
        self.dirty.lock().map(|dirty| dirty.len()).unwrap_or(0)
    }

    /// Every repo owed a sweep — dirty first (most-recently-active first),
    /// then the retry set. Both are cleared: a repo that fails again is put
    /// back by [`requeue`](Self::requeue).
    fn drain_pending(&self) -> Vec<String> {
        fn take(slot: &std::sync::Mutex<HashMap<String, f64>>) -> Vec<String> {
            let Ok(mut map) = slot.lock() else {
                return Vec::new();
            };
            let mut repos: Vec<(String, f64)> = map.drain().collect();
            // Descending by timestamp: an active editor's repo syncs before
            // idle background repos.
            repos.sort_by(|a, b| b.1.total_cmp(&a.1));
            repos.into_iter().map(|(repo, _)| repo).collect()
        }
        let mut repos = take(&self.dirty);
        repos.extend(take(&self.moved));
        repos.extend(take(&self.retrying));
        repos
    }

    /// Begin a loop for every marked repo that has none, answering each
    /// with the wake its loop sleeps on.
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    pub(crate) fn begin_loops(&self) -> Vec<(String, std::sync::Arc<tokio::sync::Notify>)> {
        let mut marked: Vec<String> = Vec::new();
        for slot in [&self.dirty, &self.moved] {
            if let Ok(map) = slot.lock() {
                marked.extend(map.keys().cloned());
            }
        }
        let Ok(mut loops) = self.loops.lock() else {
            return Vec::new();
        };
        let mut begun = Vec::new();
        for repo in marked {
            if !loops.contains_key(&repo) {
                let wake = std::sync::Arc::new(tokio::sync::Notify::new());
                loops.insert(repo.clone(), wake.clone());
                begun.push((repo, wake));
            }
        }
        begun
    }

    /// Whether the loop waking on `wake` is still the loop of `repo`: it
    /// is not once the repo is [forgotten](Self::forget).
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    pub(crate) fn is_loop_of(
        &self,
        repo: &str,
        wake: &std::sync::Arc<tokio::sync::Notify>,
    ) -> bool {
        self.loops
            .lock()
            .map(|loops| {
                loops
                    .get(repo)
                    .is_some_and(|running| std::sync::Arc::ptr_eq(running, wake))
            })
            .unwrap_or(false)
    }

    /// Claim `repo` when it has un-pushed commits or a moved upstream,
    /// dropping both marks: its loop syncs it. A mark made while it syncs
    /// is claimed on the loop's next pass, so only its newest head is
    /// pushed, never each one between. The retry set is left to the drain,
    /// so a repo that keeps failing does not spin its loop.
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    pub(crate) fn claim(&self, repo: &str) -> bool {
        let mut claimed = false;
        for slot in [&self.dirty, &self.moved] {
            if let Ok(mut map) = slot.lock() {
                claimed |= map.remove(repo).is_some();
            }
        }
        claimed
    }

    /// Record that a watch of `repo`'s upstream said it moved: its loop
    /// pulls it.
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    pub(crate) fn moved(&self, repo: &str, now: f64) {
        if let Ok(mut moved) = self.moved.lock() {
            moved.insert(repo.to_owned(), now);
        }
        self.wake(repo);
    }

    /// Begin watching `repo`, answering `false` when a watch of it is
    /// already begun.
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    pub(crate) fn begin_watching(&self, repo: &str) -> bool {
        let Ok(mut watching) = self.watching.lock() else {
            return false;
        };
        if watching.contains_key(repo) {
            return false;
        }
        watching.insert(repo.to_owned(), false);
        true
    }

    /// The watch of `repo` is running: the sweep leaves `repo` to it.
    #[cfg(any(test, all(target_arch = "wasm32", target_os = "unknown")))]
    pub(crate) fn watched(&self, repo: &str) {
        if let Ok(mut watching) = self.watching.lock() {
            watching.insert(repo.to_owned(), true);
        }
    }

    /// The watch of `repo` ended, or never began: the sweep pulls it again.
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    pub(crate) fn end_watching(&self, repo: &str) {
        if let Ok(mut watching) = self.watching.lock() {
            watching.remove(repo);
        }
    }

    /// Whether a running watch of `repo` says when it has something to pull.
    pub(crate) fn is_watched(&self, repo: &str) -> bool {
        self.watching
            .lock()
            .map(|watching| watching.get(repo).copied().unwrap_or(false))
            .unwrap_or(false)
    }

    /// Queue `repo` for a retry after a failed sweep.
    ///
    /// Deliberately NOT `mark_dirty`. `sync_repository` returns `Err` for any
    /// branch whose pull or push reported failure — an unreachable relay, an
    /// expired permit, a 5xx, a non-fast-forward push — none of which mean the
    /// repo has un-pushed local work. Folding those back into `dirty` latched
    /// the quiet-interval bypass on permanently: one repo failing against an
    /// erroring remote re-marked itself on every pass, so a hidden tab polled
    /// at the active cadence forever, burning request quota on calls that were
    /// already failing. The retry set keeps the repo in the sweep order
    /// without feeding [`dirty_count`](Self::dirty_count), so a repo that only
    /// ever fails backs off to the hidden interval, while a genuinely new
    /// local commit (which calls `mark_dirty`) re-earns the bypass.
    ///
    /// A repo refused for good is not queued: its next commit is tried.
    fn requeue(&self, repo: &str, now: f64) {
        if self
            .refused
            .lock()
            .is_ok_and(|refused| refused.contains_key(repo))
        {
            return;
        }
        if let Ok(mut retrying) = self.retrying.lock() {
            retrying.insert(repo.to_owned(), now);
        }
    }

    /// Drop `repo` from the queue without touching any other entry.
    /// Called when a space is removed: a stamp left behind would
    /// survive the reactor's [`evict`](crate::Reactor::evict) and, on the
    /// next [`drain_sync`], get folded into the union that `sync_repository`
    /// reconciles — re-acquiring (resurrecting) the just-removed repo.
    pub(crate) fn forget(&self, repo: &str) {
        if let Ok(mut dirty) = self.dirty.lock() {
            dirty.remove(repo);
        }
        if let Ok(mut retrying) = self.retrying.lock() {
            retrying.remove(repo);
        }
        if let Ok(mut moved) = self.moved.lock() {
            moved.remove(repo);
        }
        if let Ok(mut held) = self.held.lock() {
            held.retain(|(held, _)| held != repo);
        }
        self.readmit(repo);
        // Its loop, woken, finds it is no longer the repo's and ends.
        let running = self
            .loops
            .lock()
            .ok()
            .and_then(|mut loops| loops.remove(repo));
        if let Some(wake) = running {
            wake.notify_one();
        }
    }
}

/// `main` of `repo`, when this worker holds it open.
fn held_main(
    tonk: &crate::worker::TonkState,
    repo: &str,
) -> Option<std::sync::Arc<dialog_reactor::BranchState>> {
    let repos = tonk.reactor.repos().read();
    let held = repos.get(repo)?;
    held.branches().read().get("main").cloned()
}

/// Whether `main` of `repo`, open here, holds something to send that the
/// service has not refused for good.
pub(super) async fn owes_a_push(tonk: &crate::worker::TonkState, repo: &str) -> bool {
    let Some(main) = held_main(tonk, repo) else {
        return false;
    };
    let head = main.branch.revision();
    !tonk
        .sync_queue
        .is_refused(repo, head.as_ref(), now_millis())
        && has_unsent(&main.branch, &tonk.operator).await
}

/// Whether `branch` holds a head that an upstream it pushes to was not seen
/// to have. It goes by the head last seen there, which this device keeps,
/// so it asks no service.
pub(super) async fn has_unsent(
    branch: &dialog_repository::Branch,
    operator: &crate::worker::DefaultOperator,
) -> bool {
    let Some(head) = branch.revision() else {
        return false;
    };
    for upstream in branch.pushes().iter() {
        let dialog_repository::Upstream::Remote {
            remote,
            branch: name,
            ..
        } = upstream
        else {
            continue;
        };
        let seen = remote.branch(name.clone()).open().perform(operator).await;
        let seen = seen.ok().and_then(|upstream| upstream.revision());
        if seen.is_none_or(|seen| seen.tree != head.tree) {
            return true;
        }
    }
    false
}

/// How long a drain waits for the account to be moved before it syncs the
/// spaces without it.
const ACCOUNT_MOVE_WAIT: web_time::Duration = web_time::Duration::from_secs(10);

/// Says that something is under way until it is dropped, so also where that
/// ends by a panic: it would not be begun again otherwise, nor the account,
/// whose move is one, be synced.
struct Under(std::sync::Arc<std::sync::atomic::AtomicBool>);

impl Drop for Under {
    fn drop(&mut self) {
        self.0.store(false, std::sync::atomic::Ordering::Release);
    }
}

/// How long a space that could not be fetched whole is left alone.
const FETCH_AGAIN_MS: f64 = 5.0 * 60_000.0;

/// Fetch whole the spaces that an earlier release left here in part, one after
/// the other, beside the sync, and move none of them.
///
/// Such a space is moved, or shown as it is to be read, when it is opened, and
/// either needs parts of it that this device may not hold. Without this, one
/// that is opened first with no connection can't be shown, where the release
/// before showed what it had read of it.
async fn fetch_unmoved(state: &AppState) {
    use std::sync::atomic::Ordering;

    let tonk = state.read().await.clone();
    let fetching = tonk.sync_queue.fetching.clone();
    if switching_profiles(&tonk) || fetching.swap(true, Ordering::AcqRel) {
        return;
    }
    let over = Under(fetching);
    let state = state.clone();
    super::query::spawn_detached(async move {
        let _over = over;
        let fetches = async {
            for repo in super::profile_name::real_space_keys(&tonk).await {
                if !tonk.sync_queue.may_fetch(&repo, now_millis()) {
                    continue;
                }
                let space = tonk.reactor.repository(&repo).branch("main");
                let fetched = space.fetch_unmoved(&tonk.operator).await;
                if let Err(error) = &fetched {
                    log!("'{repo}' was not fetched whole: {error}");
                }
                let again = match fetched {
                    Ok(_) => f64::INFINITY,
                    Err(_) => now_millis() + FETCH_AGAIN_MS,
                };
                tonk.sync_queue.fetch_again(&repo, again);
            }
        };
        let _ = unless_swapped(&state, fetches).await;
    });
}

/// Move the account where an earlier release left it, and wait `limit` for
/// that. Whether the move is still under way then.
///
/// Its server may take the connection and never answer, which must not keep
/// the spaces of another server from syncing. The move is not given up for
/// that, since it can't be stopped halfway: it goes on by itself, and the
/// drains after this one neither start another nor wait for it.
async fn move_account_first(state: &AppState, limit: web_time::Duration) -> bool {
    use std::sync::atomic::Ordering;

    let tonk = state.read().await.clone();
    if switching_profiles(&tonk) || !super::account_state::account_waits(&tonk).await {
        return false;
    }
    let moving = tonk.sync_queue.account_moving.clone();
    if moving.swap(true, Ordering::AcqRel) {
        return true;
    }
    let (done, moved) = tokio::sync::oneshot::channel::<()>();
    let over = Under(moving.clone());
    let state = state.clone();
    super::query::spawn_detached(async move {
        let _ = unless_swapped(&state, super::account_state::move_waiting_account(&tonk)).await;
        drop(over);
        let _ = done.send(());
    });
    let deadline = crate::sleep(limit);
    futures_util::pin_mut!(moved, deadline);
    let _ = futures_util::future::select(moved, deadline).await;
    moving.load(Ordering::Acquire)
}

/// The drain's sync of `repo`.
///
/// A space its loop is syncing waits for it: the drain then finds it
/// current, rather than reconciling it a second time at once. `seen` is how
/// many syncs of it had gone through when the drain listed it, or `None` for
/// one that was marked. Where another went through since and left nothing to
/// send, that one was the drain's.
pub(super) async fn sweep_space(
    state: &AppState,
    repo: &str,
    seen: Option<u64>,
) -> Result<(), String> {
    let syncing = state.read().await.sync_queue.syncing(repo);
    let _syncing = reporting(&format!("drain waiting to sync {repo}"), syncing.lock()).await;
    if let Some(seen) = seen {
        let tonk = state.read().await.clone();
        if tonk.sync_queue.synced(repo) != seen && !owes_a_push(&tonk, repo).await {
            return Ok(());
        }
    }
    reporting(
        &format!("drain's sync of {repo}"),
        sync_repository(state, repo),
    )
    .await
}

/// Drain the sync work-queue: reconcile every repository that has un-pushed
/// commits (the dirty set) plus every currently-open repository (so a viewer
/// pulls upstream edits without committing). The union is synced through the
/// per-repo [`sync_repository`] sweep, which pulls+pushes each upstream branch
/// and honors the durable pause preference.
///
/// Five callers reach this: the per-fetch `schedule_sync_drain` (debounced,
/// generation-ticketed — the path the `<tonk-host>` idle poll to `POST
/// /api/sync` rides on, since `on_fetch` schedules it), the SW's
/// self-scheduled loop tick, `onconnectivity` (immediate reconcile on
/// regaining connectivity), `onvisibility` (immediate reconcile on a page
/// becoming visible), and the SW's own Background-Sync `onsync` (a discrete
/// OS event with no fetch to hook, so it drains directly). Every one of these
/// passes through the same `may_drain` gate first, so they never overlap.
/// Branches are synced per-repo; repos run sequentially here (the reactor
/// serializes branch state anyway), priority-ordered by activity.
pub async fn drain_sync(state: &AppState) {
    // One drain at a time, and concurrent triggers coalesce instead of
    // queueing: a keepalive beat arriving while a transact-triggered
    // drain runs would only repeat the same sweep. Whatever this beat
    // would have pushed, the next one covers. Of this profile only: another
    // in the same process has spaces of its own to send.
    let swaps = state.read().await.profile_swaps.clone();
    let Ok(_draining) = swaps.draining.try_lock() else {
        return;
    };

    // Before anything presigns: the operator's delegation expires, and a
    // drain is the regular beat this worker has to notice that on.
    // Best-effort here — a failed rotation must not take the drain down.
    // The current session keeps working until it lapses, the remote
    // boundaries below renew synchronously anyway, and the next drain
    // tries again.
    if let Err(error) = ensure_session_authority(state).await {
        log!("session authority renewal failed, keeping the current one: {error}");
    }

    // An account an earlier release left is moved before any space is synced.
    // The hub is drawn from it, and a space's push beside the move takes the
    // same thread and makes a person wait for seconds more.
    let account_moving = move_account_first(state, ACCOUNT_MOVE_WAIT).await;

    // Dirty repos first (push priority), then repos owed a retry, then every
    // other open repo (pull).
    let now = current_millis();
    // Kept before anything is asked: a profile switch from here on makes the
    // names below those of a state that is gone.
    let began = swaps.begun();
    let pending = {
        let tonk = state.read().await;
        tonk.sync_queue.drain_pending()
    };

    // Every currently-open repository — the pull population. Read the reactor's
    // cached repo map; a repo only appears once acquired, which every rendered
    // space has done. A watched repo is left to its watch, unless it holds
    // something to send: the watch tells of the upstream's changes alone, and
    // the mark of this device's own is missing for a space just connected and
    // for a commit an earlier worker made.
    let open: Vec<(String, Option<u64>)> = {
        let tonk = state.read().await.clone();
        let mut open = Vec::new();
        for repo in tonk.reactor.spaces() {
            let seen = tonk.sync_queue.synced(&repo);
            if !tonk.sync_queue.is_watched(&repo) || owes_a_push(&tonk, &repo).await {
                open.push((repo, Some(seen)));
            }
        }
        open
    };

    // Union, pending-first, de-duplicated while preserving order.
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    let order: Vec<(String, Option<u64>)> = pending
        .into_iter()
        .map(|repo| (repo, None))
        .chain(open)
        .filter(|(repo, _)| seen.insert(repo.clone()))
        .collect();

    for (repo, seen) in &order {
        if swaps.begun() != began {
            log!("drain_sync: a profile switch replaced the state this drain was sweeping");
            return;
        }
        if let Err(e) = sweep_space(state, repo, *seen).await {
            // Push didn't fully land — re-mark so the next heartbeat retries.
            log!("drain_sync: {repo} did not fully reconcile: {e}");
            if swaps.begun() != began {
                return;
            }
            let tonk = state.read().await;
            tonk.sync_queue.requeue(repo, now);
        }
    }

    if swaps.begun() != began {
        return;
    }
    // The account rides profile main, which no repository — and so no
    // reactor entry — represents in the pull population above. Sweep it
    // explicitly each drain, unless a dirty mark already routed it
    // through `sync_repository` — sweeping twice per heartbeat is the
    // exact duplication the dedicated path exists to avoid.
    let account_already_swept = {
        let tonk = state.read().await;
        let mut swept = false;
        for (repo, _) in &order {
            if super::account_state::is_account_key(&tonk, repo).await {
                swept = true;
                break;
            }
        }
        swept
    };
    // A watched account is swept when its watch says it moved, and when
    // this device commits to it, by its own loop.
    let account_watched = {
        let tonk = state.read().await;
        match super::account_state::require_ready_account_state(&tonk).await {
            Ok(ready) => tonk.sync_queue.is_watched(&ready.key),
            Err(_) => false,
        }
    };
    if !account_already_swept && !account_watched && !account_moving {
        let sweep = async {
            // A clone, not a guard: the sweep pulls and pushes the account
            // over the network, and a swap is already handled by
            // `unless_swapped`.
            let tonk = state.read().await.clone();
            if switching_profiles(&tonk) {
                return None;
            }
            Some(super::account_state::ensure_account_state_swept(&tonk).await)
        };
        let Some(swept) = unless_swapped(state, sweep).await else {
            log!("drain_sync: account sweep gave way to a profile switch");
            return;
        };
        let Some((status, swept)) = swept else {
            log!("drain_sync: account sweep deferred: a profile switch is under way");
            return;
        };
        if status != tonk_account::AccountStateStatus::Unconfigured
            && let Err(error) = swept
        {
            log!("drain_sync: account state did not fully reconcile: {error}");
        }
    }

    // Last, for each look can read definitions from a server, and nothing else
    // of the sync is to wait for one that is slow.
    let late = async {
        // A clone, not a guard: the definitions can come over the network.
        let tonk = state.read().await.clone();
        reporting(
            "the look at what came late",
            super::query::convert_late(&tonk),
        )
        .await;
    };
    if unless_swapped(state, late).await.is_none() {
        log!("drain_sync: what came late gave way to a profile switch");
        return;
    }
    fetch_unmoved(state).await;
}

/// Run `work`, logging every 30 s it is still running, so a sync that
/// never ends says which it is: a hung one holds its space's lock, and
/// the drain's, until the worker is killed.
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
async fn reporting<T>(what: &str, work: impl std::future::Future<Output = T>) -> T {
    use futures_util::future::{Either, select};
    let started = current_millis();
    let mut work = std::pin::pin!(work);
    loop {
        let tick = std::pin::pin!(crate::sleep(web_time::Duration::from_secs(30)));
        match select(work.as_mut(), tick).await {
            Either::Left((done, _)) => return done,
            Either::Right(_) => log!(
                "{what} is still running after {}s",
                ((current_millis() - started) / 1000.0) as u64
            ),
        }
    }
}

/// Off the worker there is no one to tell: `work` is awaited as it is.
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
async fn reporting<T>(_what: &str, work: impl std::future::Future<Output = T>) -> T {
    work.await
}

/// Push each local commit as it is made, and pull each head a watch
/// delivers as it arrives, rather than when a drain's schedule comes round.
///
/// A drain runs on its own schedule (a debounce, held off while a page
/// loads and after the last drain, else the loop's tick) and sweeps every
/// open repository and the account, so a change waited seconds on either
/// side for one. Instead each space gets a loop of its own the first time
/// it is marked dirty or moved, and this loop begins them: it sleeps until
/// a space with no loop is marked. Spaces sync apart, so one slow to push
/// holds up no other. It ends when `stopped` says the worker is being
/// replaced.
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
pub(crate) async fn push_loops(state: AppState, stopped: std::rc::Rc<dyn Fn() -> bool>) {
    let wake = state.read().await.sync_queue.waker();
    loop {
        let begun = state.read().await.sync_queue.begin_loops();
        for (repo, space) in begun {
            wasm_bindgen_futures::spawn_local(space_loop(
                state.clone(),
                repo,
                space,
                stopped.clone(),
            ));
        }
        wake.notified().await;
        if stopped() {
            return;
        }
    }
}

/// Sync `repo` each time it is marked dirty or moved, and sleep between.
///
/// A space committed to while it syncs is synced once more after, with its
/// newest head: the commits between are never pushed one by one. A sync
/// that fails leaves the space to the drain's retry, so a failing remote
/// does not spin it. Offline, the marks wait for the drain on
/// reconnecting. It ends when the worker is being replaced or the space is
/// forgotten.
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
async fn space_loop(
    state: AppState,
    repo: String,
    wake: std::sync::Arc<tokio::sync::Notify>,
    stopped: std::rc::Rc<dyn Fn() -> bool>,
) {
    loop {
        if stopped() {
            log!("{repo} no longer syncs here: this worker is being replaced");
            return;
        }
        let syncing = {
            let tonk = state.read().await;
            if !tonk.sync_queue.is_loop_of(&repo, &wake) {
                return;
            }
            (!crate::worker::offline() && tonk.sync_queue.claim(&repo))
                .then(|| tonk.sync_queue.syncing(&repo))
        };
        let Some(syncing) = syncing else {
            wake.notified().await;
            continue;
        };
        let _syncing = reporting(&format!("waiting to sync {repo}"), syncing.lock()).await;
        let swaps = state.read().await.profile_swaps.clone();
        let began = swaps.begun();
        let synced = reporting(&format!("sync of {repo}"), sync_repository(&state, &repo)).await;
        if swaps.begun() != began {
            // The state this loop syncs for is gone; its queue went with it.
            continue;
        }
        if let Err(error) = synced {
            log!("sync of {repo} did not fully reconcile: {error}");
            state
                .read()
                .await
                .sync_queue
                .requeue(&repo, current_millis());
        }
    }
}

/// Watch the upstream of every open repository not watched yet, so a
/// change another device makes is pulled when it lands rather than when
/// the next sweep comes round.
///
/// A repository whose `main` pulls from exactly one branch, at a service
/// that can follow it, is watched; any other, and one whose watch ends,
/// is left to the sweep, which tries the watch again on its next tick. A
/// delivered head marks the repository [`moved`](SyncQueue::moved), which
/// wakes its [`space_loop`] to sync it through the same reconciliation as a
/// sweep.
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
pub(crate) async fn watch_open_repos(state: &AppState) {
    let open: Vec<(String, std::sync::Arc<dialog_reactor::BranchState>)> = {
        let tonk = state.read().await;
        let repos = tonk.reactor.repos().read();
        repos
            .iter()
            .filter_map(|(name, repo)| {
                let branch = repo.branches().read().get("main").cloned()?;
                Some((name.clone(), branch))
            })
            .collect()
    };
    for (repo, branch) in open {
        let operator = {
            let tonk = state.read().await;
            if tonk.sync_queue.is_held(&repo, "main")
                || !is_sync_enabled(&tonk, &repo, "main").await
                || !tonk.sync_queue.begin_watching(&repo)
            {
                continue;
            }
            tonk.operator.clone()
        };
        let state = state.clone();
        wasm_bindgen_futures::spawn_local(async move {
            let held = |tonk: &crate::worker::TonkState| {
                let repos = tonk.reactor.repos().read();
                repos
                    .get(&repo)
                    .and_then(|held| held.branches().read().get("main").cloned())
            };
            watch_repo(&state, &repo, &branch, &operator, held).await;
            state.read().await.sync_queue.end_watching(&repo);
        });
    }
    watch_account(state).await;
}

/// Watch the account's upstream, as an open space's is, so another
/// device's change to it is pulled when it lands, and the drain stops
/// sweeping it on every tick to find out.
///
/// The account rides the profile's active branch, which no space
/// represents, so it is followed under the account's key: a delivered
/// head marks that key moved, and its loop sweeps the account.
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
async fn watch_account(state: &AppState) {
    let (key, branch, operator) = {
        let tonk = state.read().await;
        if tonk.sync_queue.is_account_held() {
            return;
        }
        let Ok(ready) = super::account_state::require_ready_account_state(&tonk).await else {
            return;
        };
        let Some(branch) = account_branch(&tonk) else {
            return;
        };
        if !tonk.sync_queue.begin_watching(&ready.key) {
            return;
        }
        (ready.key, branch, tonk.operator.clone())
    };
    let state = state.clone();
    wasm_bindgen_futures::spawn_local(async move {
        watch_repo(&state, &key, &branch, &operator, account_branch).await;
        state.read().await.sync_queue.end_watching(&key);
    });
}

/// The branch the account rides, as the reactor holds it.
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
fn account_branch(
    tonk: &crate::worker::TonkState,
) -> Option<std::sync::Arc<dialog_reactor::BranchState>> {
    tonk.reactor
        .profile_repo_state()?
        .branches()
        .read()
        .get(&tonk.active_branch)
        .cloned()
}

/// Follow `repo`'s upstream until the watch ends, marking the repository
/// moved and syncing it for each head that is ahead of the one known.
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
async fn watch_repo(
    state: &AppState,
    repo: &str,
    branch: &std::sync::Arc<dialog_reactor::BranchState>,
    operator: &crate::worker::DefaultOperator,
    held: impl Fn(&crate::worker::TonkState) -> Option<std::sync::Arc<dialog_reactor::BranchState>>,
) {
    use dialog_repository::{Observation, Upstream};
    use futures_util::{StreamExt as _, pin_mut};

    let upstreams = branch.branch.pulls();
    let mut each = upstreams.iter();
    let (
        Some(Upstream::Remote {
            remote,
            branch: name,
            ..
        }),
        None,
    ) = (each.next(), each.next())
    else {
        return;
    };
    let Ok(upstream) = remote.branch(name.clone()).open().perform(operator).await else {
        return;
    };
    let observations = match upstream.watch().perform(operator).await {
        Ok(observations) => observations,
        Err(error) => {
            log!("{repo} is not watched, the sweep pulls it: {error}");
            return;
        }
    };
    pin_mut!(observations);
    state.read().await.sync_queue.watched(repo);
    log!("{repo} is watched");
    // What it holds unsent goes now, rather than on the next drain's schedule.
    // The account, which no drain sweeps while it is watched, is asked here
    // alone. A sync under way is waited for, as it may be sending just that;
    // what the watch says meanwhile is kept, and its pull would wait too.
    let syncing = state.read().await.sync_queue.syncing(repo);
    let unsent = {
        let _syncing = syncing.lock().await;
        let head = branch.branch.revision();
        let refused = state
            .read()
            .await
            .sync_queue
            .is_refused(repo, head.as_ref(), now_millis());
        !refused && has_unsent(&branch.branch, operator).await
    };
    if unsent {
        // Only while it is held: a switch or a removal may have come since.
        let tonk = state.read().await;
        if held(&tonk).is_some_and(|current| std::sync::Arc::ptr_eq(&current, branch)) {
            tonk.sync_queue.mark_dirty(repo, current_millis());
        }
    }
    while let Some(observed) = observations.next().await {
        // A profile switch rebuilds the reactor, and removing the space
        // evicts it: this watch then answers to a branch nobody holds.
        let current = held(&*state.read().await);
        if !current.is_some_and(|current| std::sync::Arc::ptr_eq(&current, branch)) {
            log!("{repo} is no longer watched: its branch was replaced");
            return;
        }
        match observed {
            Ok(Observation::Advanced(_)) => {
                // Wakes its loop, which pulls the head just recorded now
                // rather than on the next drain's schedule.
                state.read().await.sync_queue.moved(repo, current_millis());
            }
            Ok(Observation::Diverged) => {
                // Nothing was recorded, and the loop's pull merges the
                // head last recorded, so ask the remote where it stands:
                // that records it. Through a handle opened for it, since
                // a fetch records against the edition its handle last saw.
                let fetched = match remote.branch(name.clone()).open().perform(operator).await {
                    Ok(fresh) => fresh
                        .fetch()
                        .perform(operator)
                        .await
                        .map(|_| ())
                        .map_err(|error| error.to_string()),
                    Err(error) => Err(error.to_string()),
                };
                if let Err(error) = fetched {
                    log!("{repo}: a diverged head could not be fetched: {error}");
                }
                state.read().await.sync_queue.moved(repo, current_millis());
            }
            Ok(Observation::Stale) => {}
            Err(error) if is_newer_format(&error) => {
                log!("{repo} is no longer watched: a newer version of tonk moved it");
                let tonk = state.read().await.clone();
                if super::account_state::is_account_key(&tonk, repo).await {
                    tonk.sync_queue.hold_account_on(&error);
                } else {
                    tonk.sync_queue.hold(repo, "main");
                    hold_stands(state, repo, "main").await;
                }
                return;
            }
            Err(error) => log!("{repo}: a watched head was not recorded: {error}"),
        }
    }
    // The socket's report says why: closed, or ended by the service.
    log!("{repo} is no longer watched: its watch ended");
}

/// Re-issue a due session's bounded in-memory grant to the same operator
/// with a later expiry. Account and profile authority survives without
/// invitation replay.
/// Build over the existing storage pool outside the state write lock, then
/// install only if the observed generation is still current. Losing
/// candidates and construction failures have no durable session effects.
pub(crate) async fn ensure_session_authority(state: &AppState) -> Result<(), TonkWorkerError> {
    // The replacement proves with the same branch's authority as the
    // session it replaces; renewing on `main` would sign the profile
    // out of its account mid-session.
    let access_branch = state.read().await.active_branch.clone();
    renew_session_with(state, move |profile, _storage| async move {
        crate::session::rotate(&profile, &access_branch).await
    })
    .await
}

async fn renew_session_with<F, Fut>(state: &AppState, build: F) -> Result<(), TonkWorkerError>
where
    F: FnOnce(
        crate::worker::DefaultProfile,
        dialog_storage::provider::storage::Storage<crate::worker::DefaultSpace>,
    ) -> Fut,
    Fut: std::future::Future<Output = Result<crate::session::Session, TonkWorkerError>>,
{
    let now = crate::session::now();
    let (profile, storage, expires_at) = {
        let tonk = state.read().await;
        (
            tonk.profile.clone(),
            tonk.storage.clone(),
            tonk.session_expires_at,
        )
    };

    if !crate::session::needs_renewal(expires_at, now) {
        return Ok(());
    }

    // Signing happens outside the write lock; existing readers finish
    // before the renewed operator and expiry are installed together.
    let session = build(profile, storage).await?;

    let mut tonk = state.write().await;
    // A concurrent drain may have rotated while this one was minting.
    // Theirs is no worse than ours, and adopting both would retire a
    // session that requests are already presenting.
    if tonk.session_expires_at != expires_at {
        return Ok(());
    }

    tonk.operator = session.operator;
    tonk.session_expires_at = session.expires_at;
    Ok(())
}

/// `POST /api/sync` — an external sync poke.
///
/// Deliberately does NO work of its own: the drain is scheduled by the SW's
/// `on_fetch`, which runs `schedule_sync_drain` for EVERY request (debounced,
/// generation-ticketed) before routing. So merely *reaching* this route already
/// enqueued a coalesced drain on the event's `wait_until`. Draining here too
/// would fire a second, un-debounced drain and stack it on the scheduled one —
/// so the poke participates in the same scheduling machinery precisely by
/// leaving the drain to `on_fetch`.
///
/// The steady cadence is SW-owned (the self-scheduled sync loop in
/// `worker.rs`); this route remains for debug tooling and for the page's
/// keepalive, which rides it to keep the worker alive.
///
/// It is NOT a reliable way to force an immediate reconcile. The drain it
/// schedules goes through `may_drain` like every other, so on a hidden page
/// with nothing to push it can be refused for up to the hidden interval —
/// a poke asks; it does not compel. A caller that genuinely needs a prompt
/// pull should make the page visible (`onvisibility` drains directly) or
/// land a local commit, which bypasses the quiet interval. Always `200`
/// either way: the poke is fire-and-forget and the response says nothing
/// about whether a drain ran.
#[wasm_compat]
pub async fn drain() -> Json<serde_json::Value> {
    Json(serde_json::json!({ "ok": true }))
}

/// A millisecond wall-clock stamp for activity priority. `Date.now()` in the SW
/// event context (not the reactor's deterministic paths). Native builds (tests)
/// have no clock dependency here, so they return 0 — priority ordering is moot
/// off-wasm.
fn current_millis() -> f64 {
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    {
        js_sys::Date::now()
    }
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    {
        0.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::router::UpstreamConfiguration;

    #[cfg(target_arch = "wasm32")]
    use wasm_bindgen_test::wasm_bindgen_test_configure;
    #[cfg(target_arch = "wasm32")]
    wasm_bindgen_test_configure!(run_in_browser);

    fn with_upstream() -> BranchConfiguration {
        BranchConfiguration {
            upstream: Some(UpstreamConfiguration {
                remote: "origin".to_string(),
                branch: "main".to_string(),
            }),
            revision: None,
        }
    }

    fn without_upstream() -> BranchConfiguration {
        BranchConfiguration {
            upstream: None,
            revision: None,
        }
    }

    #[dialog_common::test]
    fn it_selects_only_branches_with_an_upstream() {
        let branches = HashMap::from([
            ("main".to_string(), with_upstream()),
            ("scratch".to_string(), without_upstream()),
        ]);
        assert_eq!(branches_to_sync(&branches), vec!["main".to_string()]);
    }

    #[dialog_common::test]
    fn it_returns_branches_sorted_for_a_stable_sweep_order() {
        let branches = HashMap::from([
            ("zeta".to_string(), with_upstream()),
            ("alpha".to_string(), with_upstream()),
        ]);
        assert_eq!(
            branches_to_sync(&branches),
            vec!["alpha".to_string(), "zeta".to_string()]
        );
    }

    #[dialog_common::test]
    fn it_returns_empty_when_no_branch_has_an_upstream() {
        let branches = HashMap::from([("main".to_string(), without_upstream())]);
        assert!(branches_to_sync(&branches).is_empty());
    }

    fn authorization_failure(error: AuthorizeError) -> crate::reactor::ReactorError {
        crate::reactor::ReactorError::Pull(PullError::Publish(PublishError::Authorization(error)))
    }

    #[dialog_common::test]
    fn it_classifies_revocation_from_the_typed_reason() {
        let error = sync_failure(&authorization_failure(AuthorizeError::Revoked {
            subject: dialog_capability::did!("key:zSubject"),
            certificate: None,
            revocation: None,
        }));
        assert!(matches!(
            error,
            TonkWorkerError::Upstream {
                status: 403,
                code: Some(ref code),
                ..
            } if code == "CREDENTIAL_REVOKED"
        ));
    }

    #[dialog_common::test]
    fn it_classifies_no_chain_as_a_refusal_not_a_failure() {
        let subject = dialog_capability::did!("key:zSubject");
        let error = sync_failure(&authorization_failure(AuthorizeError::UnprovenSubject {
            claimed: dialog_capability::did!("key:zHolder"),
            authorized: subject,
        }));
        assert!(matches!(
            error,
            TonkWorkerError::Upstream {
                status: 403,
                code: Some(ref code),
                ..
            } if code == "ACCESS_DENIED"
        ));
    }

    /// A space a newer version of tonk moved is neither unavailable nor in
    /// conflict, on a pull or a push: waiting and pulling again help neither.
    #[dialog_common::test]
    fn it_asks_for_an_update_when_the_upstream_is_in_a_newer_format() {
        use dialog_corpus::DialogCorpusError;

        let newer = || DialogCorpusError::NewerFormat {
            level: 1,
            reads_up_to: 0,
        };
        for error in [
            crate::reactor::ReactorError::from(PullError::from(newer())),
            crate::reactor::ReactorError::from(dialog_repository::PushError::from(newer())),
        ] {
            let failure = super::sync_failure(&error);
            assert!(super::is_newer_format_failure(&failure), "{failure:?}");
            assert!(failure.to_string().contains("update the app"), "{failure}");
        }
    }

    #[dialog_common::test]
    fn it_does_not_ask_for_an_update_when_the_network_failed() {
        use dialog_repository::{FetchRemoteBranchError, ResolveError};

        let error = crate::reactor::ReactorError::from(PullError::FetchRemoteBranch(
            FetchRemoteBranchError::Resolve(ResolveError::Io(std::io::Error::other(
                "connection refused",
            ))),
        ));
        let TonkWorkerError::Upstream { code, .. } = super::sync_failure(&error) else {
            panic!("a sync failure is an upstream one");
        };
        assert_eq!(code.as_deref(), Some("SYNC_UNAVAILABLE"));
    }

    #[dialog_common::test]
    fn it_holds_a_branch_until_it_syncs_or_its_space_is_forgotten() {
        let queue = super::SyncQueue::default();
        queue.hold("space", "main");
        assert!(queue.is_held("space", "main"));
        assert!(!queue.is_held("space", "draft"));
        assert!(!queue.is_held("other", "main"));
        queue.release("space", "main");
        assert!(!queue.is_held("space", "main"));
        queue.hold("space", "main");
        queue.forget("space");
        assert!(!queue.is_held("space", "main"));
    }

    #[dialog_common::test]
    fn it_maps_revocation_registry_outages_to_sync_unavailable() {
        let error = sync_failure(&authorization_failure(AuthorizeError::Unavailable {
            detail: "revocation registry offline".to_string(),
        }));
        assert!(matches!(
            error,
            TonkWorkerError::Upstream {
                status: 503,
                code: Some(ref code),
                ..
            } if code == "SYNC_UNAVAILABLE"
        ));
    }

    #[dialog_common::test]
    fn it_counts_a_repo_as_dirty_until_the_drain_takes_it() {
        let queue = SyncQueue::default();
        assert_eq!(queue.dirty_count(), 0, "a fresh queue holds nothing");

        queue.mark_dirty("notes", 1_000.0);
        assert_eq!(queue.dirty_count(), 1, "a commit marks its repo dirty");

        assert_eq!(queue.drain_pending(), vec!["notes".to_string()]);
        assert_eq!(
            queue.dirty_count(),
            0,
            "the drain takes the repo, so nothing is pending after it",
        );
    }

    #[dialog_common::test]
    fn it_orders_dirty_repos_by_most_recent_commit() {
        let queue = SyncQueue::default();
        queue.mark_dirty("stale", 1_000.0);
        queue.mark_dirty("active", 9_000.0);
        assert_eq!(
            queue.drain_pending(),
            vec!["active".to_string(), "stale".to_string()],
            "the repo the user is editing syncs first",
        );
    }

    /// The latch this split exists to prevent: `sync_repository` returns `Err`
    /// for any relay failure — unreachable host, expired permit, 5xx,
    /// non-fast-forward push — none of which mean un-pushed local work. When
    /// a failure re-marked the repo dirty, one repo failing against a broken
    /// remote held the quiet-interval bypass open forever, so a hidden tab
    /// polled at the active cadence indefinitely against a remote that was
    /// already erroring.
    #[dialog_common::test]
    fn it_stops_counting_a_repo_that_only_ever_fails() {
        let queue = SyncQueue::default();
        queue.mark_dirty("notes", 1_000.0);

        // Ten drains, each one failing and requeueing the repo.
        for pass in 0..10 {
            let now = 2_000.0 + f64::from(pass) * 2_000.0;
            assert_eq!(
                queue.drain_pending(),
                vec!["notes".to_string()],
                "a failing repo must keep being retried",
            );
            queue.requeue("notes", now);
            assert_eq!(
                queue.dirty_count(),
                0,
                "a repo awaiting retry is not pending local work",
            );
        }
    }

    #[dialog_common::test]
    fn it_lets_a_new_commit_re_earn_the_bypass_after_a_failure() {
        let queue = SyncQueue::default();
        queue.mark_dirty("notes", 1_000.0);
        queue.drain_pending();
        queue.requeue("notes", 2_000.0);
        assert_eq!(queue.dirty_count(), 0);

        // The user edits again: genuinely un-pushed new work, bypass earned.
        queue.mark_dirty("notes", 3_000.0);
        assert_eq!(
            queue.dirty_count(),
            1,
            "a new local commit still bypasses the quiet interval",
        );
    }

    #[dialog_common::test]
    fn it_sweeps_dirty_repos_before_retries() {
        let queue = SyncQueue::default();
        queue.requeue("failing", 9_000.0);
        queue.mark_dirty("edited", 1_000.0);
        assert_eq!(
            queue.drain_pending(),
            vec!["edited".to_string(), "failing".to_string()],
            "un-pushed local work has push priority over a retry",
        );
    }

    /// A head refused for good is not sent again until the device is let in
    /// anew or some time has passed; a refusal that may pass is not kept.
    #[dialog_common::test]
    fn it_asks_again_after_a_refusal() {
        let queue = SyncQueue::default();
        let refused = |code: &str| TonkWorkerError::Upstream {
            status: 403,
            code: Some(code.to_owned()),
            message: String::new(),
        };
        let denied = refused("ACCESS_DENIED");
        queue.note_refusal("notes", None, Err(&denied), 1_000.0);
        assert!(queue.is_refused("notes", None, 2_000.0));
        queue.requeue("notes", 2_000.0);
        assert!(queue.drain_pending().is_empty());
        assert!(!queue.is_refused("notes", None, 1_000.0 + REFUSED_MS));

        queue.readmit("notes");
        assert!(!queue.is_refused("notes", None, 2_000.0));

        let away = refused("SYNC_UNAVAILABLE");
        queue.note_refusal("notes", None, Err(&away), 1_000.0);
        assert!(!queue.is_refused("notes", None, 2_000.0));
    }

    // `forget` is service-worker scoped (wasm-gated), so this one is too.
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    #[dialog_common::test]
    fn it_forgets_a_removed_repo_from_both_sets() {
        let queue = SyncQueue::default();
        queue.mark_dirty("gone", 1_000.0);
        queue.requeue("gone", 1_000.0);
        queue.forget("gone");
        assert_eq!(queue.dirty_count(), 0);
        assert!(
            queue.drain_pending().is_empty(),
            "a removed space must not be resurrected by a leftover stamp",
        );
    }
}

/// Overlay tests — wasm-only (needs IndexedDB / branch IO via the service-worker
/// host).
#[cfg(all(test, target_arch = "wasm32", target_os = "unknown"))]
mod overlay_tests {
    use wasm_bindgen_test::wasm_bindgen_test_configure;
    wasm_bindgen_test_configure!(run_in_service_worker);

    use dialog_query::{Output as _, Query, Term};
    use tonk_schema::{petname, prelude::DidExt as _};

    use crate::router::{api_router_with_state, tests::put_repo, tests::test_state};

    #[dialog_common::test]
    async fn it_stamps_the_self_identity_overlay_on_load() {
        let (app, state, _lsp) = api_router_with_state(test_state().await);
        let key = put_repo(&app, "chip-space").await;
        let tonk = state.read().await;
        super::publish_self_identity(&tonk, &key, "main").await;

        let session = tonk
            .reactor
            .repository(&key)
            .branch("main")
            .acquire(&tonk.operator)
            .await
            .unwrap();

        let entity: dialog_corpus::Entity = tonk_schema::Replica::SELF_STATE_HERE.parse().unwrap();
        let rows: Vec<tonk_schema::ProfileIdentity> = session
            .state
            .stack()
            .query()
            .select(Query::<tonk_schema::ProfileIdentity> {
                this: Term::from(entity),
                did: Term::var("did"),
                name: Term::var("name"),
            })
            .perform(&tonk.operator)
            .try_vec()
            .await
            .unwrap();

        assert_eq!(rows.len(), 1, "expected one state:self row");
        assert_eq!(
            rows[0].name.0,
            petname(&tonk.profile.did()),
            "name must be the petname when no override is set",
        );
        assert_eq!(
            rows[0].did.0,
            tonk.profile.did().this(),
            "did must match the profile DID for the sigil",
        );
    }
}

/// Session renewal tests exercise the worker's state replacement boundary.
#[cfg(all(test, target_arch = "wasm32", target_os = "unknown"))]
mod renewal_tests {
    use wasm_bindgen_test::wasm_bindgen_test_configure;
    wasm_bindgen_test_configure!(run_in_service_worker);

    use super::{ensure_session_authority, renew_session_with};
    use crate::router::tests::test_state;
    use crate::router::{AppState, api_router_with_state};

    async fn operator_did(state: &AppState) -> String {
        state.read().await.operator.did().to_string()
    }

    async fn revision(state: &AppState) -> Option<dialog_repository::Revision> {
        let tonk = state.read().await;
        dialog_repository::Repository::from(tonk.profile.credential().clone())
            .branch(dialog_repository::ACCESS_BRANCH)
            .open()
            .perform(&tonk.operator)
            .await
            .unwrap()
            .revision()
    }

    #[dialog_common::test]
    async fn it_replaces_a_due_session_once_without_committing() {
        let (_app, state, _lsp) = api_router_with_state(test_state().await);
        let before = operator_did(&state).await;
        let head = revision(&state).await;
        let due = crate::session::now();
        state.write().await.session_expires_at = due;
        ensure_session_authority(&state).await.unwrap();
        let renewed = operator_did(&state).await;
        let extended = state.read().await.session_expires_at;
        assert_eq!(before, renewed, "renewal keeps the operator key");
        assert!(extended > due, "renewal extends the grant");
        assert_eq!(revision(&state).await, head);
        {
            let tonk = state.read().await;
            let proof = tonk
                .profile
                .access()
                .prove(
                    dialog_capability::Subject::from(tonk.profile.did())
                        .attenuate(dialog_effects::Use),
                )
                .audience(&tonk.operator)
                .perform(&tonk.operator)
                .await
                .unwrap();
            assert_eq!(proof.duration.expiration, Some(tonk.session_expires_at));
            assert_eq!(
                proof.proofs.last().unwrap().0.audience(),
                &tonk.operator.did()
            );
        }
        ensure_session_authority(&state).await.unwrap();
        assert_eq!(operator_did(&state).await, renewed);
        assert_eq!(state.read().await.session_expires_at, extended);
    }

    #[dialog_common::test]
    async fn it_keeps_the_current_session_when_construction_fails() {
        let (_app, state, _lsp) = api_router_with_state(test_state().await);
        let before = operator_did(&state).await;
        let head = revision(&state).await;
        let due = crate::session::now();
        state.write().await.session_expires_at = due;
        let result = renew_session_with(&state, |_, _| async {
            Err(crate::TonkWorkerError::Internal(
                "injected session construction failure".into(),
            ))
        })
        .await;
        assert!(result.is_err());
        assert_eq!(operator_did(&state).await, before);
        assert_eq!(state.read().await.session_expires_at, due);
        assert_eq!(revision(&state).await, head);
    }

    #[dialog_common::test]
    async fn it_installs_only_one_concurrent_candidate() {
        let (_app, state, _lsp) = api_router_with_state(test_state().await);
        let head = revision(&state).await;
        state.write().await.session_expires_at = crate::session::now();
        // Both candidates carry the same operator key, so the loser marks
        // its expiry to tell the two apart.
        let losing = u64::MAX;
        let (ready_tx, ready_rx) = tokio::sync::oneshot::channel();
        let (installed_tx, installed_rx) = tokio::sync::oneshot::channel();
        let winner = async {
            renew_session_with(&state, |profile, _storage| async move {
                ready_rx.await.unwrap();
                crate::session::rotate(&profile, crate::router::repository::PROFILE_BRANCH).await
            })
            .await
            .unwrap();
            let installed = state.read().await.session_expires_at;
            installed_tx.send(()).unwrap();
            installed
        };
        let loser = renew_session_with(&state, |profile, _storage| async move {
            let candidate =
                crate::session::rotate(&profile, crate::router::repository::PROFILE_BRANCH)
                    .await
                    .unwrap();
            ready_tx.send(()).unwrap();
            installed_rx.await.unwrap();
            Ok(crate::session::Session {
                expires_at: losing,
                ..candidate
            })
        });
        let (installed, result) = futures_util::join!(winner, loser);
        result.unwrap();
        assert_ne!(installed, losing);
        assert_eq!(state.read().await.session_expires_at, installed);
        assert_eq!(revision(&state).await, head);
        ensure_session_authority(&state).await.unwrap();
        assert_eq!(state.read().await.session_expires_at, installed);
    }
}

/// Publishing over `/sync/push` while another writer moves upstream.
#[cfg(all(test, not(all(target_arch = "wasm32", target_os = "unknown"))))]
mod push_conflict_tests {
    use axum::{
        Router,
        body::Body,
        http::{Request, StatusCode},
    };
    use tower::ServiceExt;

    use crate::router::repository::profile_library_tests::test_state;
    use crate::router::{AppState, api_router_with_state};

    /// A sync holds the state across its remote round trips. A profile
    /// swap used to wait for it, so one slow sync held a sign-out for as
    /// long as it ran; the swap now tells it to give way.
    #[dialog_common::test]
    async fn it_releases_a_held_state_guard_when_a_profile_swap_begins() {
        let state: AppState = std::sync::Arc::new(crate::StateLock::new(test_state().await));
        let held = {
            let state = state.clone();
            tokio::spawn(async move {
                super::unless_swapped(&state, async {
                    let _guard = state.read().await;
                    std::future::pending::<()>().await
                })
                .await
            })
        };
        while state.try_write().is_ok() {
            tokio::task::yield_now().await;
        }
        let waiting = std::time::Duration::from_millis(50);
        assert!(
            tokio::time::timeout(waiting, state.write()).await.is_err(),
            "the held guard keeps the swap waiting until it is told to give way"
        );

        state.read().await.profile_swaps.clone().begin();
        let swapped = tokio::time::timeout(std::time::Duration::from_secs(5), state.write()).await;
        assert!(swapped.is_ok(), "the swap takes the state at once");
        drop(swapped);
        assert!(
            held.await.unwrap().is_none(),
            "the work that gave way answers that it did not finish"
        );
    }

    #[test]
    fn publication_backoff_is_capped_and_stops_at_the_window() {
        let mut retry = super::PublicationRetry::new();
        for _ in 0..32 {
            let delay = retry.delay().expect("within publication window");
            assert!(delay >= web_time::Duration::from_millis(12));
            assert!(delay <= web_time::Duration::from_secs(1));
        }
        retry.started = web_time::Instant::now() - super::PUBLICATION_RETRY_WINDOW;
        assert!(retry.delay().is_none(), "expired windows admit no retry");
        assert!(
            !retry.admits_retry(),
            "a reconciliation that crosses the window admits no conditional publication"
        );
    }

    async fn post(app: &Router, uri: String, body: &str) -> (StatusCode, serde_json::Value) {
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(uri)
                    .method("POST")
                    .header("content-type", "text/plain")
                    .body(Body::from(body.to_owned()))
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = response.status();
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        (status, serde_json::from_slice(&body).unwrap_or_default())
    }

    async fn put_repo(app: &Router, label: &str) -> String {
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(format!("/api/repository/{label}"))
                    .method("PUT")
                    .header("content-type", "application/json")
                    .body(Body::from("{}"))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::CREATED);
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let info: crate::router::RepositoryInfo = serde_json::from_slice(&body).unwrap();
        info.name
    }

    /// `main` tracks a sibling `upstream` branch: the in-process stand-in
    /// for a remote that another writer can advance directly.
    async fn repo_with_sibling_upstream(state: &AppState, app: &Router, label: &str) -> String {
        let repo = put_repo(app, label).await;
        let tonk = state.read().await;
        let repository = tonk
            .reactor
            .repository(&repo)
            .acquire(&tonk.operator)
            .await
            .unwrap();
        let upstream = repository
            .repository()
            .branch("upstream")
            .open()
            .perform(&tonk.operator)
            .await
            .unwrap();
        let main = tonk
            .reactor
            .repository(&repo)
            .branch("main")
            .acquire(&tonk.operator)
            .await
            .unwrap();
        main.handle()
            .set_upstream(&upstream)
            .perform(&tonk.operator)
            .await
            .unwrap();
        repo
    }

    async fn commit(app: &Router, repo: &str, branch: &str, marker: &str) {
        let (status, body) = post(
            app,
            format!("/api/repository/{repo}/branch/{branch}/claim/assert/test:{marker}/test/value"),
            marker,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "commit '{marker}': {body}");
    }

    async fn push(app: &Router, repo: &str) -> (StatusCode, serde_json::Value) {
        post(
            app,
            format!("/api/repository/{repo}/branch/main/sync/push"),
            "",
        )
        .await
    }

    async fn holds(state: &AppState, repo: &str, branch: &str, marker: &str) -> bool {
        use futures_util::StreamExt as _;
        let tonk = state.read().await;
        let session = tonk
            .reactor
            .repository(repo)
            .branch(branch)
            .acquire(&tonk.operator)
            .await
            .unwrap();
        session.handle().refresh(&tonk.operator).await.unwrap();
        let selector = dialog_corpus::Selector::new()
            .of(format!("test:{marker}").parse().unwrap())
            .the("test/value".parse().unwrap());
        let facts = session
            .handle()
            .claims()
            .select(selector)
            .perform(&tonk.operator)
            .await
            .unwrap();
        std::pin::pin!(facts).next().await.is_some()
    }

    #[dialog_common::test]
    async fn it_publishes_local_changes_after_another_writer_moves_upstream() {
        let (app, state, _lsp) = api_router_with_state(test_state().await);
        let repo = repo_with_sibling_upstream(&state, &app, "push-after-upstream-moved").await;

        commit(&app, &repo, "main", "base").await;
        let (status, body) = push(&app, &repo).await;
        assert_eq!(status, StatusCode::OK, "first publish: {body}");

        // Another writer lands on upstream after our last pull, and we
        // commit locally on top of the stale base.
        commit(&app, &repo, "upstream", "theirs").await;
        commit(&app, &repo, "main", "ours").await;

        let (status, body) = push(&app, &repo).await;
        assert_eq!(
            status,
            StatusCode::OK,
            "publish after upstream moved: {body}"
        );
        assert!(holds(&state, &repo, "upstream", "ours").await);
        assert!(holds(&state, &repo, "upstream", "theirs").await);
        assert!(holds(&state, &repo, "main", "theirs").await);
    }
}

/// What a member's replica reads from its own store once a sync pulled a
/// head another device moved.
///
/// Native only: the two replicas and the access service they sync through
/// are built from the native test states, and the remote reads are counted
/// at that service. The pull is the worker's sync on both targets, and
/// what it asks of dialog is covered on wasm by dialog-repository's
/// `it_reads_what_it_held_after_adopting_a_head_another_device_moved`.
#[cfg(all(test, not(all(target_arch = "wasm32", target_os = "unknown"))))]
mod held_sync_tests {
    use axum::extract::{Path, State};
    use axum::{Extension, Json};

    use crate::router::AppState;
    use crate::router::evaluate::evaluate_body;

    const NOTE: &str = "(concept :note/title :the xyz.tonk.test/note-title :as text)";

    /// Assert notes `from..to` on `state`'s replica of `key`.
    async fn write_notes(state: &AppState, key: &str, from: usize, to: usize, declare: bool) {
        let mut document = if declare {
            format!("{NOTE}\n")
        } else {
            String::new()
        };
        for index in from..to {
            document.push_str(&format!(
                "(assert (id:note-{index} :note/title \"Note {index}\"))\n"
            ));
        }
        let tonk = state.read().await;
        evaluate_body(&tonk, key, "main", document, true)
            .await
            .unwrap_or_else(|error| panic!("the notes are written: {error}"));
    }

    /// How many notes `state`'s replica of `key` reads.
    async fn notes(state: &AppState, key: &str) -> usize {
        let tonk = state.read().await;
        evaluate_body(
            &tonk,
            key,
            "main",
            "(select (?note :note/title ?title))".to_owned(),
            false,
        )
        .await
        .unwrap_or_else(|error| panic!("the notes are read: {error}"))
        .matches_after
        .first()
        .map(|block| block.results.len())
        .unwrap_or(0)
    }

    /// How many requests the access service has authorized so far. A
    /// block a replica fetches from the remote is one: its permit.
    async fn authorized(service: &str) -> u64 {
        let ingest: serde_json::Value = reqwest::get(format!("{service}/_test/ingest"))
            .await
            .expect("the service answers")
            .json()
            .await
            .expect("the count parses");
        ingest["invocations"].as_u64().expect("a count")
    }

    /// B-10: a member that read a space, and then synced a head the founder
    /// moved, reads the space again without asking the service for a
    /// block.
    ///
    /// A space's sync pulled by reference, so the head moved and every
    /// leaf the founder had changed stayed on the service: the member's
    /// next load of a page it had just shown waited on the network for
    /// them, and failed offline (`BUG-213`). The sync now pulls a space with
    /// `Download::QueriedRanges`, which fetches what the member holds of
    /// the space before the head moves.
    #[dialog_common::test]
    async fn it_reads_a_synced_space_without_the_service() {
        let (tonk, service, root, remote) =
            crate::router::account_state::tests::ready_account_state(None).await;
        let endpoint = service
            .address
            .access_service_url
            .trim_end_matches('/')
            .to_owned();
        let grant =
            tonk_identity::delegation::mint_device_delegation(root.clone(), &tonk.profile.did())
                .await
                .expect("the device grant mints");
        crate::router::identity::persist_root(
            &tonk,
            tonk_worker_api::SaveRootRequest {
                credential_id: "held-sync-test".to_string(),
                delegation_hex: hex::encode(grant.to_bytes().expect("the grant serializes")),
                passkey: None,
                encryption_key: None,
            },
        )
        .await
        .expect("the root persists");
        let founder: AppState = std::sync::Arc::new(crate::StateLock::new(tonk));
        let key = crate::router::repository::create_space_inner(&founder, "Held", None)
            .await
            .expect("the space creates");
        crate::router::repository::enable_sync_inner(&founder, &key, &remote)
            .await
            .expect("the remote attaches");
        write_notes(&founder, &key, 0, 400, true).await;

        let origin = crate::axum::RequestOrigin::parse("https://local.example/")
            .unwrap_or_else(|_| panic!("the origin parses"));
        let Json(invited) = crate::router::create_invite::create_invite(
            State(founder.clone()),
            Path(key.clone()),
            Extension(origin),
            axum::body::Bytes::new(),
        )
        .await
        .expect("the founder mints an invite");
        super::sync_repository(&founder, &key)
            .await
            .expect("the founder syncs");

        let member = crate::router::command::tests::native::test_state().await;
        {
            let member = member.read().await;
            crate::router::join::join_invite(&member, invited.url().as_str())
                .await
                .expect("the member joins");
        }
        super::sync_repository(&member, &key)
            .await
            .expect("the member syncs");
        assert_eq!(
            notes(&member, &key).await,
            400,
            "the member reads the notes"
        );
        let before = authorized(&endpoint).await;
        assert_eq!(notes(&member, &key).await, 400);
        assert_eq!(
            authorized(&endpoint).await,
            before,
            "the member holds what it read"
        );

        // The founder takes the member's join, adds notes on top of it and
        // syncs, and the member syncs the head that results.
        super::sync_repository(&founder, &key)
            .await
            .expect("the founder syncs");
        write_notes(&founder, &key, 400, 900, false).await;
        super::sync_repository(&founder, &key)
            .await
            .expect("the founder syncs");
        super::sync_repository(&member, &key)
            .await
            .expect("the member syncs");

        let before = authorized(&endpoint).await;
        assert_eq!(
            notes(&member, &key).await,
            900,
            "the member reads the head it synced"
        );
        assert_eq!(
            authorized(&endpoint).await,
            before,
            "what the member read from its own store before the sync, it \
             reads from it after"
        );

        service.stop().await.expect("the service stops");
    }
}
