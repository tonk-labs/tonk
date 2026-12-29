//! `/transact` route — accepts a structured
//! [`TransactRequest`] and drives the reactor's
//! [`TransactionBuilder`] directly, preserving per-mutation
//! durable/transient classification: a transient claim is a command,
//! written `.at(channel_layer())`, and the commit is one dispatch
//! through the branch's session that lands it in `channel:`.
//!
//! See `plan/transact-endpoint.md`. Unlike `/evaluate`, this
//! route bypasses tonk-notation: callers send a typed wire
//! shape so the reactor's commit pipeline knows what's
//! transient without re-querying the schema.
//!
//! [`TransactionBuilder`]: crate::reactor::TransactionBuilder

use ::axum::{
    Extension, Json,
    body::Bytes,
    extract::{Path, State},
    http::HeaderMap,
};
use dialog_repository::Revision;
use serde::{Deserialize, Serialize};
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
use tokio::sync::oneshot;
use tonk_common::log;
use tonk_handler_macros::wasm_compat;
use tonk_schema::claim::{Claim, TransactRequest};
use tonk_worker_api::{Commits, Invocation, InvokeRequest};

use super::AppState;
use super::sync::now_millis;
use crate::TonkWorkerError;
use crate::broadcast::{LOCAL_COMMIT_CHANNEL, Notification, broadcast};
use crate::reactor::{BranchReference, ReactorError};

/// Path parameters for the repository-scoped route.
#[derive(Debug, Deserialize)]
pub struct TransactPath {
    /// The repository name.
    pub repo: String,
    /// The branch name.
    pub branch: String,
}

/// Path parameters for the profile-scoped route. The profile is
/// a singleton, so no `repo` segment.
#[derive(Debug, Deserialize)]
pub struct ProfileTransactPath {
    /// The branch name.
    pub branch: String,
}

/// Response body for `/transact`. Mirrors the commit-side
/// surface of [`tonk_worker_api::EvaluateResponse`] minus
/// the query blocks: revision before/after and a claim count.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TransactResponse {
    /// Revision of the branch before the commit, if any.
    pub revision_before: Option<Revision>,
    /// Revision of the branch after the commit.
    pub revision_after: Option<Revision>,
    /// Commit summary — currently just the number of claims
    /// (asserts + retracts) submitted to the builder. Effect
    /// evaluation may grow this once it lands.
    pub commits: Commits,
}

/// `POST /api/repository/{repo}/branch/{branch}/transact`
#[wasm_compat]
pub async fn transact(
    State(state): State<AppState>,
    Path(path): Path<TransactPath>,
    client: Option<Extension<super::ClientId>>,
    lifetime: Option<Extension<crate::worker::FetchLifetime>>,
    _headers: HeaderMap,
    body: Bytes,
) -> Result<Json<TransactResponse>, TonkWorkerError> {
    if let Ok(InvokeRequest { invoke }) = serde_json::from_slice(&body) {
        return send(state, path, client, lifetime, _headers, invoke).await;
    }
    if super::names_profile(&state, &path.repo).await {
        let path = ProfileTransactPath {
            branch: path.branch,
        };
        return transact_profile(State(state), Path(path), client, lifetime, _headers, body).await;
    }
    log!("transact repo={}, branch={}", path.repo, path.branch);
    // First use of a directory-listed space this device has not
    // replicated mounts it on demand, as `query` and `GET /api/repository`
    // do. This route needs it as much: a page's `tonk:load` site stamp
    // arrives here, and on a space the device had not pulled yet the
    // stamp found no branch to acquire and gave up silently, while the
    // guest's first query mounted the space a moment later. Nothing
    // re-ran the stamp, so the site never resolved its route and the
    // page sat on its loading placeholder for good.
    {
        // A clone, not a guard: mounting can pull the space over the
        // network, and a guard held across that keeps every writer, and
        // every reader queued behind one, waiting on the remote.
        let tonk_state = state.read().await.clone();
        super::adopt::mount_on_first_use(&tonk_state, &state, &path.repo).await;
    }
    // A read lock on `TonkState` — concurrent transactions and syncs don't
    // serialize on the outer lock. Transactions instead serialize on the
    // per-branch transactor lock (taken inside `transact_on_branch`); sync
    // coordinates via the head CAS. So a tab's commit never blocks behind an
    // in-flight sync (the bug that made pause-mid-sync feel dead).
    let (response, commands) = {
        let tonk_state = state.read().await;
        let tonk_branch = tonk_state
            .reactor
            .repository(&path.repo)
            .branch(&path.branch);
        let client = client.as_ref().map(|Extension(id)| id.clone());
        transact_on_branch(&tonk_state, tonk_branch, client, body).await?
    };
    // Mark the repo dirty so the next sync drain pushes its new commits — but
    // ONLY if the commit actually moved the tree. The SW owns the sync
    // work-queue (the page only pokes `POST /api/sync` on a heartbeat); a
    // commit here is the authoritative "this repo has un-pushed changes"
    // signal, and a transact whose data didn't change has none.
    //
    // This is not hypothetical: every page load fires the transient
    // `tonk:load` site stamp through this route. A command lands in
    // `channel:`, never in the tree, so the commit lands with an IDENTICAL
    // tree hash (only the revision's `moment` ticks) — yet it used to
    // enqueue the repo, so every single reload scheduled a push of nothing.
    if response.0.revision_before.as_ref().map(|r| &r.tree)
        != response.0.revision_after.as_ref().map(|r| &r.tree)
    {
        let tonk_state = state.read().await;
        tonk_state.sync_queue.mark_dirty(&path.repo, now_millis());
    }
    announce_local_commit(
        &path.branch,
        &response.0.revision_before,
        &response.0.revision_after,
    );
    // Run the commands the dispatch landed in `channel:` (now that the
    // state lock is released, so each command's `execute` can re-acquire
    // it) and then drain the polls this request scheduled. `run_commands`
    // always drains — even with no commands — so the durable commit's
    // scheduled poll fans out. The origin is the repo + branch this commit
    // landed in, plus the client that asked, so a handler can post a
    // page-capability effect (e.g. navigation) back to it.
    let origin = super::CommandOrigin {
        repo: path.repo,
        branch: path.branch,
        client: client.map(|Extension(id)| id),
    };
    // Run the command providers (route stamping, invite, join, …) and the
    // post-commit poll drain WITHOUT blocking this response. A command's
    // `execute` can be slow — `tonk:load`'s route match + site stamp is ~1s on a
    // cold content branch — and the client (`<tonk-site>`) doesn't read the
    // command's result from this response: it observes the stamp through its live
    // subscription, which the command's scheduled poll broadcasts when it lands.
    // Awaiting the providers here serialized the iframe boot behind the command;
    // detaching them returns the commit (~40ms) immediately and lets the command
    // finish in the background under the fetch event's `waitUntil` lifetime.
    run_commands_detached(state, origin, commands, lifetime).await;
    Ok(response)
}

/// Send the command a page named, as the document that sends it
/// ([`tonk_document::invoke`]): checked, landed and answered as a document is
/// that a person writes, so what a page may send is said in one place.
async fn send(
    state: AppState,
    path: TransactPath,
    client: Option<Extension<super::ClientId>>,
    lifetime: Option<Extension<crate::worker::FetchLifetime>>,
    headers: HeaderMap,
    invocation: Invocation,
) -> Result<Json<TransactResponse>, TonkWorkerError> {
    log!(
        "invoke {} repo={}, branch={}",
        invocation.command,
        path.repo,
        path.branch
    );
    let document = {
        let profile = super::names_profile(&state, &path.repo).await;
        let tonk_state = state.read().await.clone();
        if !profile {
            super::adopt::mount_on_first_use(&tonk_state, &state, &path.repo).await;
        }
        let repository = match profile {
            true => tonk_state.reactor.profile_repository(),
            false => tonk_state.reactor.repository(&path.repo),
        };
        let env = &tonk_state.operator;
        let session = repository.branch(&path.branch).acquire(env).await;
        let session = session.map_err(reactor_to_error)?;
        let concepts = tonk_document::names::concepts(session.state.stack(), env).await;
        let concepts = concepts.map_err(|error| TonkWorkerError::Internal(error.to_string()))?;
        tonk_document::invoke::document(&concepts, &invocation)
            .map_err(|error| TonkWorkerError::Router(error.to_string()))?
    };
    let Json(sent) = super::evaluate::evaluate(
        State(state),
        Path(super::evaluate::EvaluatePath {
            repo: path.repo,
            branch: path.branch,
        }),
        axum::extract::Query(Default::default()),
        client,
        lifetime,
        headers,
        document.into(),
    )
    .await?;
    Ok(Json(TransactResponse {
        revision_before: sent.revision_before,
        revision_after: sent.revision_after,
        commits: Commits {
            claims: sent.commits.claims,
            entities: Default::default(),
        },
    }))
}

/// [`transact`] for the profile's own repository, which [`transact`]
/// hands a request naming it. A sealed guest is refused, and the commit's
/// origin names no space.
#[wasm_compat]
async fn transact_profile(
    State(state): State<AppState>,
    Path(path): Path<ProfileTransactPath>,
    client: Option<Extension<super::ClientId>>,
    lifetime: Option<Extension<crate::worker::FetchLifetime>>,
    _headers: HeaderMap,
    body: Bytes,
) -> Result<Json<TransactResponse>, TonkWorkerError> {
    log!("transact profile branch={}", path.branch);
    if let Some(Extension(client)) = &client {
        refuse_sealed(&state, client).await?;
    }
    let (response, commands) = {
        let tonk_state = state.read().await;
        let tonk_branch = tonk_state.reactor.profile_repository().branch(&path.branch);
        let client = client.as_ref().map(|Extension(id)| id.clone());
        transact_on_branch(&tonk_state, tonk_branch, client, body).await?
    };
    announce_local_commit(
        &path.branch,
        &response.0.revision_before,
        &response.0.revision_after,
    );
    // Profile-branch commits carry an empty `repo` origin: the profile
    // repository is not in the named-repo namespace, and no command
    // landed here loads an origin repository by name. The originating
    // client is carried so the join command can post its navigate message
    // back to the exact tab that asked. `run_commands` always drains the
    // scheduled polls, even with no commands, so the durable commit fans
    // out.
    let origin = super::CommandOrigin {
        repo: String::new(),
        branch: path.branch,
        client: client.map(|Extension(id)| id),
    };
    // Detached like the repository-scoped `transact` above: the commit returns
    // now, the command providers + poll drain run in the background and broadcast
    // their writes to subscribers when they land.
    run_commands_detached(state, origin, commands, lifetime).await;
    Ok(response)
}

/// Refuse `client` a write of the profile's branch where it is a sealed
/// guest: it is bound to its view's space and branch.
pub(super) async fn refuse_sealed(
    state: &AppState,
    client: &super::ClientId,
) -> Result<(), TonkWorkerError> {
    let bindings = state.read().await.view_bindings.clone();
    match bindings.read().await.contains_key(client) {
        true => Err(TonkWorkerError::Forbidden(
            "sealed guests may not write the profile branch".into(),
        )),
        false => Ok(()),
    }
}

/// Announce a durable commit on [`LOCAL_COMMIT_CHANNEL`] so
/// cross-cutting listeners (the page's analytics) hear about writes
/// to any repo without subscribing to per-endpoint channels. A no-op
/// transact leaves the head unchanged and announces nothing.
pub(super) fn announce_local_commit(
    branch: &str,
    before: &Option<Revision>,
    after: &Option<Revision>,
) {
    if let Some(revision) = after
        && before != after
    {
        broadcast(
            LOCAL_COMMIT_CHANNEL,
            &Notification {
                branch: branch.to_owned(),
                revision: revision.clone(),
            },
        );
    }
}

/// Run [`super::run_commands`] as background work so it never blocks the
/// triggering response (shared by the transact and evaluate routes). The
/// service worker attaches the promise to the originating fetch event;
/// hosted writers await the effects before pushing and answering, and native
/// builds run them inline as well.
pub(super) async fn run_commands_detached(
    state: AppState,
    origin: super::CommandOrigin,
    pending: Option<Pending>,
    lifetime: Option<Extension<crate::worker::FetchLifetime>>,
) {
    #[cfg(all(
        target_arch = "wasm32",
        target_os = "unknown",
        not(feature = "hosted-writer")
    ))]
    match lifetime {
        Some(Extension(lifetime)) => {
            let promise = wasm_bindgen_futures::future_to_promise(async move {
                run_pending(&state, origin, pending).await;
                Ok(wasm_bindgen::JsValue::UNDEFINED)
            });
            if let Err(error) = lifetime.extend(&promise) {
                log!(
                    "transact: failed to extend fetch lifetime for the command providers: {error:?}"
                );
            }
        }
        None => wasm_bindgen_futures::spawn_local(async move {
            run_pending(&state, origin, pending).await;
        }),
    }
    #[cfg(not(all(
        target_arch = "wasm32",
        target_os = "unknown",
        not(feature = "hosted-writer")
    )))]
    {
        let _ = lifetime;
        run_pending(&state, origin, pending).await;
    }
}

/// What a route has left to do once it has answered: the effect its
/// dispatch landed on the branch at the origin, or the commands it
/// took for a branch that has no stack, which go through the profile's
/// ([`relay_commands`](super::relay_commands)).
pub(super) enum Pending {
    /// The stack's providers over what the dispatch landed.
    Landed(dialog_repository::Effect),
    /// Commands for a branch with no stack: an absent repository, or a
    /// branch nobody has made yet.
    Relay(dialog_corpus::Changes),
}

/// Run what the route left pending. With nothing pending the request's
/// scheduled polls are still drained, so a durable commit's
/// subscribers hear of it.
async fn run_pending(state: &AppState, origin: super::CommandOrigin, pending: Option<Pending>) {
    match pending {
        Some(Pending::Landed(effect)) => super::run_commands(state, origin, Some(effect)).await,
        Some(Pending::Relay(commands)) => super::relay_commands(state, origin, commands).await,
        None => super::run_commands(state, origin, None).await,
    }
}

async fn transact_on_branch<'a>(
    tonk_state: &'a crate::worker::TonkState,
    tonk_branch: BranchReference<'a>,
    client: Option<super::ClientId>,
    body: Bytes,
) -> Result<(Json<TransactResponse>, Option<Pending>), TonkWorkerError> {
    let request: TransactRequest = serde_json::from_slice(&body)
        .map_err(|e| TonkWorkerError::Router(format!("invalid TransactRequest body: {e}")))?;

    // A transact carrying ONLY commands writes nothing durable — the
    // canonical case is `tonk:load`, the site stamp, whose effect lands in
    // the session overlay (device-local, dies with the worker) and never
    // touches the branch. Failing it because the repository has not been
    // replicated yet is wrong twice over: there is no write to reject,
    // and the page that needs the stamp is exactly the page sitting on a
    // space it has just asked to join. Its claim was lost, so the site
    // was never stamped and the view sat on a spinner even after the
    // repo arrived.
    //
    // Durable claims still require the branch: a write to a repository
    // this device does not hold is a genuine error, not an absence.
    //
    // A command on a branch this device does not hold has no session to
    // land in `channel:`, so these two paths hand the command's facts to
    // the providers directly (`transient_changes`) instead of reading them
    // back from the layer. That is the one place a command reaches a
    // provider without going through dialog.
    let all_transient = request
        .claims
        .iter()
        .all(|claim| claim.application().is_transient());

    let session = match tonk_branch.acquire(&tonk_state.operator).await {
        Ok(session) => session,
        Err(error) if all_transient && !request.claims.is_empty() && is_absence(&error) => {
            // Emit the commands WITHOUT a branch: they are the payload
            // the providers need (this is how `tonk:load` reaches its
            // handler), and none of them writes to storage. Returning an
            // empty `Changes` here instead would answer 200 and still
            // drop the command, which is the same silent loss with a
            // friendlier status code.
            let transients = transient_changes(request.claims)?;
            return Ok((
                Json(TransactResponse {
                    revision_before: None,
                    revision_after: None,
                    commits: Commits::default(),
                }),
                (!transients.is_empty()).then_some(Pending::Relay(transients)),
            ));
        }
        Err(error) => return Err(reactor_to_error(error)),
    };

    let revision_before = session.handle().revision();
    let claim_count = request.claims.len();

    // A branch with no head is one nobody has made yet: a tab opening
    // `/space/{branch}@{did}` asserts its `tonk:load` here before the
    // branch exists. Committing would publish an empty first revision and
    // make the branch, which only `space/create-branch` may do. With only
    // commands there is nothing durable to write, and no library on the
    // branch whose rules could derive anything from them, so hand them to
    // the providers as the absent-repository path above does.
    if all_transient && revision_before.is_none() && !request.claims.is_empty() {
        let transients = transient_changes(request.claims)?;
        return Ok((
            Json(TransactResponse {
                revision_before: None,
                revision_after: None,
                commits: Commits::default(),
            }),
            (!transients.is_empty()).then_some(Pending::Relay(transients)),
        ));
    }

    // No claims: short-circuit to a no-op response so callers
    // can submit empty batches without paying for a commit.
    if request.claims.is_empty() {
        return Ok((
            Json(TransactResponse {
                revision_before: revision_before.clone(),
                revision_after: revision_before,
                commits: Commits::default(),
            }),
            None,
        ));
    }

    // The asking client rides on the tick, a row of `channel:` itself
    // beside the commands, so their providers read it from the tick.
    let mut builder = tonk_branch.transaction();
    if let Some(entity) = client
        .as_ref()
        .and_then(|client| crate::reactor::control::client_entity(&client.0))
    {
        builder = builder.stamp(
            crate::reactor::control::client(),
            dialog_corpus::Value::Entity(entity),
        );
    }
    for source in request.claims {
        // Validate and type-coerce the wire claim against its
        // predicate's declared types before it can emit any facts. A
        // mismatch (e.g. a string into an `as: signed-integer` field
        // that isn't an integral float) is the caller's error.
        let claim = Claim::try_from(source)
            .map_err(|e| TonkWorkerError::Router(format!("invalid claim: {e}")))?;
        builder = builder.apply(claim);
    }

    // The per-branch transactor lock that serializes commits is taken INSIDE
    // the reactor's `commit().dispatch()` (so no commit path — route or direct
    // handler — can sidestep it). Taking it here too would deadlock: the
    // mutex is not re-entrant. The dispatch answers with the head it left
    // and the effect of the commands it landed in the stack's `channel:`
    // layer: this dispatch's alone. Empty → nothing to run.
    let landed = builder
        .commit()
        .dispatch(&tonk_state.operator)
        .await
        .map_err(reactor_to_error)?;
    let commands = (!landed.effect.is_empty()).then_some(Pending::Landed(landed.effect));

    Ok((
        Json(TransactResponse {
            revision_before,
            revision_after: Some(landed.revision),
            commits: Commits {
                claims: claim_count,
                entities: Default::default(),
            },
        }),
        commands,
    ))
}

#[cfg(all(test, target_arch = "wasm32", target_os = "unknown"))]
mod profile_write_boundary {
    use wasm_bindgen_test::wasm_bindgen_test_configure;
    wasm_bindgen_test_configure!(run_in_service_worker);

    use axum::{Extension, body::Bytes, http::HeaderMap};
    use std::sync::Arc;
    use tonk_schema::claim::TransactRequest;

    use super::{transact, transact_profile};
    use crate::{
        TonkWorkerError,
        router::{AppState, ClientId, ViewBinding},
    };

    /// Build a test `AppState` containing a single view-bound client.
    /// Returns the state and the `ClientId` of that client.
    async fn test_state_with_view_bound_client() -> (AppState, ClientId) {
        let state = crate::router::tests::test_state().await;
        let app_state: AppState = Arc::new(crate::StateLock::new(state));
        let client_id = ClientId("sealed-guest-test".to_owned());
        let bindings = app_state.read().await.view_bindings.clone();
        bindings.write().await.insert(
            client_id.clone(),
            ViewBinding {
                repo: "some-repo".to_owned(),
                branch: "main".to_owned(),
            },
        );
        (app_state, client_id)
    }

    #[dialog_common::test]
    async fn it_rejects_profile_writes_from_sealed_guest_clients() {
        // Arrange: a TonkState whose view_bindings registry contains
        // `client_id` (i.e. this client is a sealed guest bound to a
        // {repo, branch}).
        let (state, client_id) = test_state_with_view_bound_client().await;
        // Serialize an empty TransactRequest as the body — empty claims
        // trigger the short-circuit path, so without the auth guard this
        // call would succeed (proving the guard is the gating change).
        let body_bytes = Bytes::from(
            serde_json::to_vec(&TransactRequest::default()).expect("TransactRequest serializes"),
        );

        // Act
        let result = transact_profile(
            axum::extract::State(state),
            axum::extract::Path(super::ProfileTransactPath {
                branch: "main".to_owned(),
            }),
            Some(Extension(client_id)),
            None,
            HeaderMap::new(),
            body_bytes,
        )
        .await;

        // Assert
        assert!(
            matches!(result, Err(TonkWorkerError::Forbidden(_))),
            "sealed-guest clients must not write profile/meta, got: {:?}",
            result,
        );
    }

    /// The profile's repository is reached through the repository route
    /// by its DID, and the write boundary holds there: a sealed guest
    /// naming the profile by its key is refused as it is through the
    /// alias, and the branch is left where it was.
    #[dialog_common::test]
    async fn it_rejects_sealed_guest_writes_naming_the_profile_by_its_did() {
        use dialog_capability::Principal as _;

        let (state, client_id) = test_state_with_view_bound_client().await;
        let (profile, branch, before) = {
            let tonk = state.read().await;
            let head = tonk
                .reactor
                .profile_repository()
                .branch(&tonk.active_branch)
                .acquire(&tonk.operator)
                .await
                .expect("the profile branch opens")
                .handle()
                .revision();
            (
                tonk.profile.did().to_string(),
                tonk.active_branch.clone(),
                head,
            )
        };
        let body_bytes = Bytes::from(
            serde_json::to_vec(&TransactRequest::default()).expect("TransactRequest serializes"),
        );

        let result = transact(
            axum::extract::State(state.clone()),
            axum::extract::Path(super::TransactPath {
                repo: profile,
                branch: branch.clone(),
            }),
            Some(Extension(client_id)),
            None,
            HeaderMap::new(),
            body_bytes,
        )
        .await;

        assert!(
            matches!(result, Err(TonkWorkerError::Forbidden(_))),
            "a sealed guest must not write the profile by its DID, got: {result:?}",
        );
        let tonk = state.read().await;
        let after = tonk
            .reactor
            .profile_repository()
            .branch(&branch)
            .acquire(&tonk.operator)
            .await
            .expect("the profile branch opens")
            .handle()
            .revision();
        assert_eq!(after, before, "nothing was written");
    }
}

/// Bucket an all-transient claim list into a [`dialog_corpus::Changes`]
/// without a branch.
///
/// Mirrors what `TransactionBuilder::apply` does for the transient case,
/// minus the branch it has no need for: transients are dispatched to
/// command handlers and swept, never written to storage. This is what
/// lets a `tonk:load` site stamp reach its handler while the repository
/// is still absent.
fn transient_changes(
    claims: Vec<tonk_schema::claim::SourceClaim>,
) -> Result<dialog_corpus::Changes, TonkWorkerError> {
    // `Statement` carries the `assert`/`retract` methods on the plan.
    use dialog_corpus::Statement as _;
    use tonk_schema::transact::application_plan_from_predicate;

    let mut changes = dialog_corpus::Changes::new();
    for source in claims {
        let claim = Claim::try_from(source)
            .map_err(|e| TonkWorkerError::Router(format!("invalid claim: {e}")))?;
        match claim {
            Claim::Assert(application) => {
                application_plan_from_predicate(application).assert(&mut changes);
            }
            Claim::Retract(application) => {
                application_plan_from_predicate(application).retract(&mut changes);
            }
        }
    }
    Ok(changes)
}

/// Whether this failure means "there is nothing here" rather than
/// "something went wrong". Mirrors the query router's classifier: an
/// unreplicated repository or an uncreated branch is an absence.
fn is_absence(err: &ReactorError) -> bool {
    matches!(
        err,
        ReactorError::RepositoryNotFound { .. } | ReactorError::BranchNotFound { .. }
    )
}

fn reactor_to_error(err: ReactorError) -> TonkWorkerError {
    match err {
        ReactorError::Shutdown => TonkWorkerError::Internal(err.to_string()),
        ReactorError::RepositoryNotFound { .. } | ReactorError::BranchNotFound { .. } => {
            TonkWorkerError::NotFound(err.to_string())
        }
        ReactorError::QueryFailed(_)
        | ReactorError::Commit(_)
        | ReactorError::Pull(_)
        | ReactorError::Download(_)
        | ReactorError::UnreadableHead { .. }
        | ReactorError::Push(_)
        | ReactorError::Upgrade { .. } => TonkWorkerError::Internal(err.to_string()),
    }
}

/// A command asserted through `/transact` reaches its provider by way
/// of the branch's stack: the route writes it `.at(channel_layer())`,
/// the dispatch lands it in `channel:` once it has published, the
/// dispatch's report names it, and the route performs the stack's
/// providers over it after answering. Natively, against a real space,
/// so the chain is dialog's and not a mirror of the request.
#[cfg(all(test, not(all(target_arch = "wasm32", target_os = "unknown"))))]
mod channel_layer {
    use axum::body::Bytes;
    use dialog_corpus::Value;

    use super::{Pending, transact_on_branch};
    use crate::router::ClientId;
    use crate::router::command::tests::{Ping, drain_ping_log, drain_ping_tags, ping_turn};
    use crate::router::command::{CommandOrigin, CommandProviders, Surface, run_commands};
    use crate::router::repository::{
        BranchConfiguration, RepositoryConfiguration, create_repository,
    };
    use tonk_schema::prelude::DidExt as _;

    /// A space with a `main` branch, on a state whose vocabulary is
    /// `Ping` alone, a command of a space branch.
    async fn space_with_ping() -> (crate::router::AppState, String) {
        let state = crate::router::command::tests::native::test_state().await;
        let repo = create_repository(
            &*state.read().await,
            "control-layer",
            &RepositoryConfiguration::default().branch("main", BranchConfiguration::default()),
        )
        .await
        .expect("the space is created")
        .did()
        .repo_key()
        .to_owned();
        {
            let mut tonk = state.write().await;
            tonk.shared_mut().commands = CommandProviders::new().command::<Ping>(Surface::Space);
        }
        (state, repo)
    }

    /// The wire form of one `Ping` command, carrying `tag`.
    fn ping_request(tag: &str) -> Bytes {
        Bytes::from(
            serde_json::json!({
                "claims": [{
                    "op": "assert",
                    "application": {
                        "parameters": { "tag": tag },
                        "predicate": { "kind": "transient", "concept": {
                            "description": "A command whose provider records its tag.",
                            "with": {
                                "tag": { "the": "xyz.tonk.command/ping-tag", "as": "Text" }
                            }
                        } }
                    }
                }]
            })
            .to_string(),
        )
    }

    /// The wire form of one durable claim on a concept the branch has
    /// no rule over.
    fn durable_request(name: &str) -> Bytes {
        Bytes::from(
            serde_json::json!({
                "claims": [{
                    "op": "assert",
                    "application": {
                        "parameters": { "name": name },
                        "predicate": { "kind": "durable", "concept": {
                            "description": "A durable record.",
                            "with": {
                                "name": { "the": "xyz.tonk.test/control-name", "as": "Text" }
                            }
                        } }
                    }
                }]
            })
            .to_string(),
        )
    }

    /// The landed effect of what a request left pending, or none.
    fn landed(pending: Option<Pending>) -> Option<dialog_repository::Effect> {
        match pending {
            Some(Pending::Landed(effect)) => Some(effect),
            Some(Pending::Relay(_)) => panic!("a branch with a stack relays nothing"),
            None => None,
        }
    }

    /// The rows of `attribute` among what an effect holds, its tick's
    /// rows included, each as `<entity> <value>`.
    fn rows(effect: &dialog_repository::Effect, attribute: &str) -> Vec<String> {
        effect
            .commands()
            .iter()
            .flat_map(|(_, rows)| rows.iter())
            .chain(effect.tick().iter())
            .filter(|row| row.the.to_string() == attribute)
            .map(|row| match &row.is {
                Value::String(text) => text.clone(),
                Value::Entity(entity) => format!("{} {entity}", row.of),
                other => format!("{other:?}"),
            })
            .collect()
    }

    #[dialog_common::test]
    async fn a_command_lands_in_control_and_reaches_its_provider() {
        let (state, repo) = space_with_ping().await;
        let _turn = ping_turn().await;
        let _ = drain_ping_log();

        let (response, pending) = {
            let tonk = state.read().await;
            let branch = tonk.reactor.repository(&repo).branch("main");
            transact_on_branch(&tonk, branch, None, ping_request("through control:"))
                .await
                .expect("the command transacts")
        };

        // A command alone writes nothing durable: the dispatch publishes
        // nothing and answers the head it began at.
        assert_eq!(
            response.0.revision_before, response.0.revision_after,
            "a command moves no head"
        );
        // What came back is what stood in `channel:` for this dispatch:
        // the command's own facts, as the dispatch's report names them.
        let effect = landed(pending).expect("the dispatch landed its command in control:");
        assert_eq!(
            rows(&effect, "xyz.tonk.command/ping-tag"),
            vec!["through control:".to_owned()],
            "the rows the report names are the command's facts"
        );

        // The route then performs the stack's providers on them.
        run_commands(
            &state,
            CommandOrigin {
                repo: repo.clone(),
                branch: "main".to_owned(),
                client: None,
            },
            Some(effect),
        )
        .await;
        assert_eq!(
            drain_ping_tags(),
            vec!["through control:".to_owned()],
            "the provider ran once with the decoded command"
        );
    }

    /// The client a request came from rides on its commands' tick: the
    /// route stamps it on the `channel:` entity beside them, and the
    /// provider takes it from the tick — the way a navigation command
    /// finds the tab to post back to.
    #[dialog_common::test]
    async fn a_command_reaches_its_provider_with_the_client_that_asked() {
        let (state, repo) = space_with_ping().await;
        let _turn = ping_turn().await;
        let _ = drain_ping_log();

        let (_, pending) = {
            let tonk = state.read().await;
            let branch = tonk.reactor.repository(&repo).branch("main");
            transact_on_branch(
                &tonk,
                branch,
                Some(ClientId("tab-7".to_owned())),
                ping_request("navigate"),
            )
            .await
            .expect("the command transacts")
        };
        let effect = landed(pending).expect("the dispatch landed its command");
        assert_eq!(
            rows(&effect, "tonk.session/client"),
            vec!["channel: client:tab-7".to_owned()],
            "the client is a row of the channel: entity in the command's tick"
        );

        run_commands(
            &state,
            CommandOrigin {
                repo: repo.clone(),
                branch: "main".to_owned(),
                client: None,
            },
            Some(effect),
        )
        .await;
        assert_eq!(
            drain_ping_log(),
            vec![("navigate".to_owned(), Some("tab-7".to_owned()))],
            "the provider ran with the client the command was invoked with"
        );
    }

    #[dialog_common::test]
    async fn a_durable_claim_lands_no_command_and_moves_the_head() {
        let (state, repo) = space_with_ping().await;

        let (response, pending) = {
            let tonk = state.read().await;
            let branch = tonk.reactor.repository(&repo).branch("main");
            transact_on_branch(&tonk, branch, None, durable_request("kept"))
                .await
                .expect("the claim transacts")
        };

        assert!(
            landed(pending).is_none(),
            "nothing stood in control: for a durable write"
        );
        assert_ne!(
            response.0.revision_before.map(|revision| revision.tree),
            response.0.revision_after.map(|revision| revision.tree),
            "a durable claim moves the tree"
        );
    }

    #[dialog_common::test]
    async fn each_dispatch_reports_its_own_commands() {
        let (state, repo) = space_with_ping().await;

        let transact = |body: Bytes| {
            let state = state.clone();
            let repo = repo.clone();
            async move {
                let tonk = state.read().await;
                let branch = tonk.reactor.repository(&repo).branch("main");
                landed(
                    transact_on_branch(&tonk, branch, None, body)
                        .await
                        .expect("the request transacts")
                        .1,
                )
            }
        };

        let first = transact(ping_request("first")).await;
        let second = transact(ping_request("second")).await;
        let none = transact(durable_request("after")).await;

        let tag = |effect: Option<dialog_repository::Effect>| -> Vec<String> {
            effect
                .map(|effect| rows(&effect, "xyz.tonk.command/ping-tag"))
                .unwrap_or_default()
        };
        assert_eq!(tag(first), vec!["first".to_owned()]);
        assert_eq!(
            tag(second),
            vec!["second".to_owned()],
            "the second dispatch reports its own command and not the first's"
        );
        assert!(
            none.is_none(),
            "a dispatch with no command reports none left over"
        );
    }
}
