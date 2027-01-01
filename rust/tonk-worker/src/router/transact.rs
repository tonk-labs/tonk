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
    // do. This route needs it as much: a page's `:tonk/load` site stamp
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
        transact_on_branch(&tonk_state, tonk_branch, body).await?
    };
    // Mark the repo dirty so the next sync drain pushes its new commits — but
    // ONLY if the commit actually moved the tree. The SW owns the sync
    // work-queue (the page only pokes `POST /api/sync` on a heartbeat); a
    // commit here is the authoritative "this repo has un-pushed changes"
    // signal, and a transact whose data didn't change has none.
    //
    // This is not hypothetical: every page load fires the transient
    // `:tonk/load` site stamp through this route. A command lands in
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
    // `execute` can be slow — `:tonk/load`'s route match + site stamp is ~1s on a
    // cold content branch — and the client (`<tonk-site>`) doesn't read the
    // command's result from this response: it observes the stamp through its live
    // subscription, which the command's scheduled poll broadcasts when it lands.
    // Awaiting the providers here serialized the iframe boot behind the command;
    // detaching them returns the commit (~40ms) immediately and lets the command
    // finish in the background under the fetch event's `waitUntil` lifetime.
    run_commands_detached(state, origin, commands, lifetime).await;
    Ok(response)
}

/// The command by which a page says which address it opens.
const LOAD: &str = ":tonk/load";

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
    let named = {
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
        // A branch that shows a space while it waits takes no commit, and has
        // to be told which page a tab opens: the stamp goes in the session, so
        // it is sent past the branch, as to one that nobody has made.
        let opens =
            invocation.command == LOAD && repository.branch(&path.branch).may_write().is_err();
        // A branch nobody has made yet has no library that declares a command,
        // nor anything a commit should make: `:tonk/load` reaches one of a tab
        // that opens `/space/{branch}@{did}`, or a space not yet here.
        let session = match repository.branch(&path.branch).acquire(env).await {
            Ok(_) if opens => None,
            Ok(session) if session.handle().revision().is_some() => {
                // The library that declares the command comes with the move of
                // a space an earlier release wrote. So a command waits for it,
                // tries one that failed again, and is answered why it waits,
                // each as a commit is.
                session.state.retry_migration();
                super::query::migrate_while_opening(&tonk_state, repository.branch(&path.branch))
                    .await
                    .map_err(reactor_to_error)?;
                Some(session)
            }
            Ok(_) => None,
            Err(error) if is_absence(&error) => None,
            Err(error) => return Err(reactor_to_error(error)),
        };
        match session {
            Some(session) => {
                // Only the one it names: a page sends several as it opens, and
                // a space holds hundreds of concepts.
                let name = tonk_document::invoke::name(&invocation)
                    .map_err(|error| TonkWorkerError::Router(error.to_string()))?;
                let declared = tonk_document::names::named(session.state.stack(), name, env).await;
                let declared =
                    declared.map_err(|error| TonkWorkerError::Internal(error.to_string()))?;
                let document = tonk_document::invoke::document(&declared, &invocation);
                Some(document.map_err(|error| TonkWorkerError::Router(error.to_string()))?)
            }
            None => None,
        }
    };
    let Some(document) = named else {
        let command = tonk_schema::command::sent(&invocation).map_err(TonkWorkerError::Router)?;
        let origin = super::CommandOrigin {
            repo: path.repo,
            branch: path.branch,
            client: client.map(|Extension(id)| id),
        };
        run_commands_detached(state, origin, Some(Pending::Relay(command)), lifetime).await;
        return Ok(Json(TransactResponse {
            revision_before: None,
            revision_after: None,
            commits: Commits::default(),
        }));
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
        None,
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
        transact_on_branch(&tonk_state, tonk_branch, body).await?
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
            "a sealed guest may not ask for this".into(),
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
    body: Bytes,
) -> Result<(Json<TransactResponse>, Option<Pending>), TonkWorkerError> {
    let request: TransactRequest = serde_json::from_slice(&body)
        .map_err(|e| TonkWorkerError::Router(format!("invalid TransactRequest body: {e}")))?;

    if let Some(claim) = (request.claims.iter()).find(|claim| claim.application().is_transient()) {
        return Err(TonkWorkerError::Router(old_command(claim)));
    }
    let session = tonk_branch.acquire(&tonk_state.operator).await;
    let session = session.map_err(reactor_to_error)?;

    let revision_before = session.handle().revision();
    let claim_count = request.claims.len();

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

    let mut builder = tonk_branch.transaction();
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

/// What is said to a caller that sends a command as claims of its fields, the
/// form it had before 0.6.
fn old_command(claim: &tonk_schema::claim::SourceClaim) -> String {
    let fields = claim.application().parameters.keys().cloned();
    let fields = fields.filter(|field| field != "this").collect::<Vec<_>>();
    format!(
        "a command is no claim of its fields ({}) any more: send it by the name the library \
         declares, `{{\"invoke\": {{\"command\": \":space/create\", \"record\": {{\"name\": \
         \"Garden\"}}, \"this\": \"cmd:…\"}}}}`; a program that sends claims is from before 0.6 \
         and needs its update",
        fields.join(", ")
    )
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

pub(super) fn reactor_to_error(err: ReactorError) -> TonkWorkerError {
    match err {
        ReactorError::Shutdown => TonkWorkerError::Internal(err.to_string()),
        ReactorError::RepositoryNotFound { .. } | ReactorError::BranchNotFound { .. } => {
            TonkWorkerError::NotFound(err.to_string())
        }
        ReactorError::NewerFormat { repo, .. } => super::sync::newer_format_here(&repo),
        ReactorError::QueryFailed(_)
        | ReactorError::Commit(_)
        | ReactorError::Pull(_)
        | ReactorError::Download(_)
        | ReactorError::UnreadableHead { .. }
        | ReactorError::Push(_)
        | ReactorError::Upgrade { .. } => TonkWorkerError::Internal(err.to_string()),
        ReactorError::Waits { .. } => super::query::waits_for_connection(),
        ReactorError::Sending => super::query::finishes_update(),
        ReactorError::Held { .. } | ReactorError::Paused | ReactorError::ReadOnly => {
            super::query::held(&err)
        }
    }
}

/// A command asserted through `/transact` reaches its provider by way
/// of the branch's stack: the route writes it `.at(channel_layer())`,
/// the dispatch lands it in `channel:` once it has published, the
/// dispatch's report names it, and the route performs the stack's
/// providers over it after answering. Natively, against a real space,
/// so the chain is dialog's and not a mirror of the request.
#[cfg(all(test, not(target_arch = "wasm32")))]
pub(crate) mod tests {
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use serde_json::{Value as Json, json};
    use tower::ServiceExt as _;

    use crate::router::command::Surface;
    use crate::router::command::tests::{heard, listening, native::test_state, turn};
    use crate::router::evaluate::write_on;
    use crate::router::{AppState, ClientId};
    use tonk_schema::command::request;

    /// The profile's branch, which declares `:profile/rename`, and where that
    /// command is heard.
    async fn listening_profile() -> (AppState, String) {
        let state = test_state().await;
        state.write().await.shared_mut().commands = listening(Surface::Both);
        let tonk = state.read().await;
        let branch = tonk
            .reactor
            .profile_repository()
            .branch(&tonk.active_branch);
        let declared = "(concept :profile/rename :the xyz.tonk.profile/rename :as {:name text})";
        write_on(&tonk, branch, declared.into()).await;
        let at = format!("profile:tonk/branch/{}", tonk.active_branch);
        drop(tonk);
        (state, at)
    }

    /// What `/transact` answers the tab `tab-7`, which sends `body` to `at`.
    pub(crate) async fn transact(state: &AppState, at: &str, body: Json) -> (StatusCode, String) {
        let (app, _lsp) = crate::api_router_from_state(state.clone());
        let mut request = Request::builder()
            .method("POST")
            .uri(format!("/api/repository/{at}/transact"))
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        let tab = ClientId("tab-7".to_owned());
        request.extensions_mut().insert(tab);
        let response = app.oneshot(request).await.unwrap();
        let status = response.status();
        let body = axum::body::to_bytes(response.into_body(), usize::MAX);
        (
            status,
            String::from_utf8(body.await.unwrap().to_vec()).unwrap(),
        )
    }

    fn head(answer: &str) -> (Json, Json) {
        let answer: Json = serde_json::from_str(answer).unwrap();
        let tree = |at: &str| answer[at]["tree"].clone();
        (tree("revision_before"), tree("revision_after"))
    }

    fn claim(kind: &str, the: &str) -> Json {
        json!({ "claims": [{ "op": "assert", "application": {
            "parameters": { "name": "Ada" },
            "predicate": { "kind": kind, "concept": {
                "with": { "name": { "the": the, "as": "Text" } }
            } }
        } }] })
    }

    /// A command reaches its handler with the tab that sent it, and moves no
    /// head: what the page sent is kept nowhere.
    #[dialog_common::test]
    async fn a_command_is_heard_and_kept_nowhere() {
        let _turn = turn().await;
        let (state, at) = listening_profile().await;
        let sent = request(":profile/rename", json!({ "name": "Ada" }));
        let (status, answer) = transact(&state, &at, sent).await;
        assert_eq!(status, StatusCode::OK, "{answer}");
        let (before, after) = head(&answer);
        assert_eq!(before, after);
        assert_eq!(heard(), [("Ada".into(), Some("tab-7".into()))]);
    }

    /// A space not here yet declares nothing, and its commands still reach
    /// the worker that brings it.
    #[dialog_common::test]
    async fn a_command_is_heard_where_no_branch_declares_it() {
        let _turn = turn().await;
        let (state, _) = listening_profile().await;
        let sent = request(":profile/rename", json!({ "name": "Ada" }));
        let (status, answer) = transact(&state, "did:key:zNotHere/branch/main", sent).await;
        assert_eq!(status, StatusCode::OK, "{answer}");
        assert_eq!(heard(), [("Ada".into(), Some("tab-7".into()))]);
    }

    /// A command as an earlier release sent it is refused, and told how to be
    /// sent now: nothing hears it.
    #[dialog_common::test]
    async fn a_command_of_an_earlier_release_is_refused_in_words() {
        let _turn = turn().await;
        let (state, at) = listening_profile().await;
        let old = claim("transient", "xyz.tonk.command.profile-rename/name");
        let (status, answer) = transact(&state, &at, old).await;
        assert!(status.is_client_error(), "{status} {answer}");
        assert!(answer.contains("invoke"), "{answer}");
        assert_eq!(heard(), []);
    }

    #[dialog_common::test]
    async fn a_durable_claim_moves_the_head() {
        let _turn = turn().await;
        let (state, at) = listening_profile().await;
        let kept = claim("durable", "xyz.tonk.test/control-name");
        let (status, answer) = transact(&state, &at, kept).await;
        assert_eq!(status, StatusCode::OK, "{answer}");
        let (before, after) = head(&answer);
        assert_ne!(before, after);
        assert_eq!(heard(), []);
    }

    /// A space on this device that holds a field as 0.5 stored it, in a branch
    /// laid out as 0.5 did.
    pub(crate) async fn space_of_an_earlier_release(state: &AppState) -> dialog_varsig::Did {
        use dialog_varsig::Principal as _;

        let space = dialog_credentials::ed25519::Ed25519Signer::generate().await;
        let space = space.unwrap().did();
        lay_out_space_earlier(state, &space).await;
        space
    }

    /// The same, of this device's person, who may sync it.
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    pub(crate) async fn own_space_of_an_earlier_release(state: &AppState) -> dialog_varsig::Did {
        use dialog_varsig::Principal as _;

        let signer = dialog_credentials::ed25519::Ed25519Signer::generate().await;
        let owned = dialog_repository::Repository::from(signer.unwrap());
        {
            let tonk = state.read().await;
            let grant = owned.access().claim(&owned).delegate(tonk.profile.did());
            let grant = grant.perform(&tonk.operator).await.expect("it is granted");
            let kept = tonk.profile.access().save(grant).perform(&tonk.operator);
            kept.await.expect("the grant is kept");
        }
        lay_out_space_earlier(state, &owned.did()).await;
        owned.did()
    }

    /// Mount `space`, and lay it out as an earlier release did.
    async fn lay_out_space_earlier(state: &AppState, space: &dialog_varsig::Did) {
        use dialog_corpus::{Changes, Entity, Statement as _};
        use dialog_query::the;

        let key = space.to_string();
        let tonk = state.read().await;
        crate::router::join::mount_replica_with_configuration(&tonk, space, Default::default())
            .await
            .expect("the replica mounts");

        let branch = tonk.reactor.repository(&key).branch("main");
        let branch = branch.acquire(&tonk.operator).await.unwrap();
        let branch = branch.handle().clone();
        let entity = |of: &str| of.parse::<Entity>().unwrap();
        let field = entity("the:7cVfgArCheMR6Cs4t6vz5rfnqd56vZq4ndaBrY5xkxXy");
        let mut facts = Changes::new();
        let id = the!("db.attribute/id").of(field.clone());
        id.is("xyz.late.plant/name".to_owned()).assert(&mut facts);
        let kind = the!("db.attribute/as").of(field.clone());
        kind.is(entity("text:")).assert(&mut facts);
        let pick = the!("db.attribute/pick").of(field);
        pick.is(entity("last:")).assert(&mut facts);
        let written = branch.transaction().assert(facts).commit();
        let written = written.perform(&tonk.operator).await.unwrap();
        written.publish().perform(&tonk.operator).await.unwrap();
        let disowned = tonk_migration::helpers::disown(&branch, &tonk.operator).await;
        disowned.expect("nothing says that it is of this release");
        let earlier = branch.rekey_storage(0).perform(&tonk.operator).await;
        earlier.expect("the branch is laid out the earlier way");
    }

    /// Name a server for `space`'s branch `name` that nothing answers at.
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    pub(crate) async fn serve_out_of_reach(
        state: &AppState,
        space: &dialog_varsig::Did,
        name: &str,
    ) {
        serve_at(state, space, name, "http://127.0.0.1:9").await;
    }

    /// Name the server at `endpoint` for `space`'s branch `name`.
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    pub(crate) async fn serve_at(
        state: &AppState,
        space: &dialog_varsig::Did,
        name: &str,
        endpoint: &str,
    ) {
        let tonk = state.read().await;
        let key = space.to_string();
        let main = tonk.reactor.repository(&key).branch(name);
        let main = main.acquire(&tonk.operator).await.expect("it opens");
        let address = dialog_remote_ucan::UcanAddress::new(endpoint);
        let address = dialog_repository::SiteAddress::Ucan(address);
        let there = tonk_account::peer::connect(address, space.clone(), &tonk.operator).await;
        let there = there.expect("it connects").branch(name).open();
        let there = there.perform(&tonk.operator).await.expect("it is named");
        let served = main.handle().set_upstream(there).perform(&tonk.operator);
        served.await.expect("it is synced there");
    }

    /// The first thing a page sends of a space 0.5 wrote is `:tonk/load`, and
    /// the library that declares it comes with the move. The command is
    /// answered when the space is moved, and told why where its person has
    /// not asked for that, which leaves the space as it was.
    #[dialog_common::test]
    async fn a_command_to_a_space_of_an_earlier_release_waits_for_its_move() {
        let _trial = dialog_reactor::trial::helpers::as_of(dialog_reactor::trial::Build::Trial);
        let state = test_state().await;
        let space = space_of_an_earlier_release(&state).await;
        let key = space.to_string();
        let pending = async || {
            let tonk = state.read().await;
            let branch = tonk.reactor.repository(&key).branch("main");
            branch.migration_pending(&tonk.operator).await.unwrap()
        };
        let at = format!("{key}/branch/main");
        let load = || {
            json!({ "invoke": {
                "command": ":tonk/load", "record": { "path": "/" }, "this": "site:one"
            } })
        };

        let (status, answer) = transact(&state, &at, load()).await;
        assert_eq!(status, StatusCode::CONFLICT, "{answer}");
        assert!(answer.contains("EARLIER_RELEASE"), "{answer}");
        assert!(pending().await, "the space is as it was");
        // One that writes is told so as well: it may never be converted, and
        // what was typed must not wait here for that.
        let kept = || claim("durable", "xyz.tonk.test/control-name");
        let (status, answer) = transact(&state, &at, kept()).await;
        assert_eq!(status, StatusCode::CONFLICT, "{answer}");
        assert!(answer.contains("EARLIER_RELEASE"), "{answer}");
        assert!(pending().await, "nothing was written");

        crate::router::library::convert_space(&space);
        let (status, answer) = transact(&state, &at, load()).await;
        assert_eq!(status, StatusCode::OK, "{answer}");
        assert!(!pending().await, "the space is moved");
        let (status, answer) = transact(&state, &at, kept()).await;
        assert_eq!(status, StatusCode::OK, "{answer}");
    }
}
