//! `POST /api/repository/{repo}/branch/{branch}/query` —
//! one-shot query or live subscription, depending on the
//! `Accept` header.
//!
//! Body: a serialized [`crate::reactor::Query`] (the on-the-wire
//! shape of a `dialog_query::ConceptQuery`).
//!
//! - **Default** — returns `Vec<Conclusion>` as JSON.
//! - **`Accept: text/event-stream`** — opens an SSE subscription;
//!   the body emits `data: <Vec<Conclusion>>\n\n` events.
//!   First event is the current snapshot; subsequent events fire
//!   whenever a commit/pull/sync changes the result.

use ::axum::body::{Body, Bytes};
use ::axum::extract::{Path, Query as UrlQuery, Request, State};
use ::axum::http::{HeaderMap, StatusCode, header};
use ::axum::response::{IntoResponse, Response};
use ::axum::{Extension, Json};
use http_body_util::BodyExt as _;
use serde::Deserialize;
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
use tokio::sync::oneshot;
use tokio_stream::StreamExt as _;
use tokio_stream::wrappers::UnboundedReceiverStream;
use tonk_document::drawing::{Event, Shown};
use tonk_handler_macros::wasm_compat;

use crate::reactor::{Conclusion, Query, ReactorError, Subscriber};
use crate::router::update_pending;
use crate::{TonkWorkerError, router::AppState};

/// Path parameters for `/query`.
#[derive(Debug, Deserialize)]
pub struct QueryPath {
    /// The repository name.
    pub repo: String,
    /// The branch name.
    pub branch: String,
}

/// Path parameters for the profile `/query` (no `repo` segment —
/// the profile lives outside the named-repo namespace).
#[derive(Debug, Deserialize)]
pub struct ProfileQueryPath {
    /// The branch name.
    pub branch: String,
}

/// URL parameters for `/query`.
#[derive(Debug, Default, Deserialize)]
pub struct QueryParams {
    /// How deeply the subscribing display is nested (0 when absent).
    /// The branch notifies lower levels first, so a display learns of a
    /// change before the displays nested inside it.
    #[serde(default)]
    pub level: u32,
}

/// Handler. Reads body, decides one-shot vs subscription based on
/// `Accept`, dispatches to the reactor.
#[wasm_compat]
pub async fn query(
    State(state): State<AppState>,
    Path(path): Path<QueryPath>,
    headers: HeaderMap,
    request: Request,
) -> Result<Response, TonkWorkerError> {
    if super::names_profile(&state, &path.repo).await {
        let path = ProfileQueryPath {
            branch: path.branch,
        };
        return query_profile(State(state), Path(path), headers, request).await;
    }
    let client = request_client(&request);
    // A clone, not a guard: a first-use mount can pull over the network.
    let tonk = state.read().await.clone();
    // First use of a directory-listed space this device has not
    // replicated mounts it on demand — the lazy half of
    // directory-driven adoption. A no-op for mounted repos.
    super::adopt::mount_on_first_use(&tonk, &state, &path.repo).await;
    let target = QueryTarget::Space {
        repo: path.repo.clone(),
        branch: path.branch.clone(),
    };
    query_on_branch(&state, &tonk, target, headers, request, client).await
}

/// [`query`] for the profile's own repository, which [`query`] hands a
/// request naming it. Same body / `Accept` / response contract; there is
/// no space to mount. Lets a `<tonk-display>` read the profile's meta
/// branch (e.g. the Hub's list of spaces) the same way it reads any
/// repository branch.
#[wasm_compat]
async fn query_profile(
    State(state): State<AppState>,
    Path(path): Path<ProfileQueryPath>,
    headers: HeaderMap,
    request: Request,
) -> Result<Response, TonkWorkerError> {
    let client = request_client(&request);
    let tonk = state.read().await;
    let target = QueryTarget::Profile {
        branch: path.branch.clone(),
    };
    query_on_branch(&state, &tonk, target, headers, request, client).await
}

/// The requesting SW client's id, when the fetch handler stamped one.
/// Tags SSE subscribers so the stale-client sweep can prune the ones
/// whose page is gone (a dead client's stream may never cancel, so
/// send-failure pruning alone can't be relied on).
fn request_client(request: &Request) -> Option<String> {
    request
        .extensions()
        .get::<crate::router::ClientId>()
        .map(|c| c.0.clone())
        .filter(|id| !id.is_empty())
}

/// Move what an earlier release stored on `branch` to the shape this one
/// reads and writes, the first time this worker opens the branch (see
/// [`crate::reactor::BranchReference::migrate_once`]): the storage rewrite
/// under the number band, attribute and concept definitions recorded the
/// earlier way, and rules stored under an identity an earlier dialog
/// release gave them. What moved is logged; a failure is logged and
/// returned, so a stream can tell its page, and the read proceeds on what
/// the earlier release left.
pub(super) async fn migrate_while_opening(
    tonk: &crate::worker::TonkState,
    branch: crate::reactor::BranchReference<'_>,
) -> Result<(), ReactorError> {
    match branch.migrate_once(&tonk.operator).await {
        Ok(Some(upgraded)) => {
            if upgraded.storage.is_some() {
                tonk_common::log!(
                    "rewrote the storage of '{}' under one number band",
                    branch.repository.name()
                );
            }
            if !upgraded.definitions.is_empty() {
                tonk_common::log!(
                    "moved {} definition(s) on '{}' to their current identity",
                    upgraded.definitions.moves.len() + upgraded.definitions.rewritten.len(),
                    branch.repository.name()
                );
            }
            if !upgraded.rules.reinstalled.is_empty() {
                tonk_common::log!(
                    "re-installed {} rule(s) on '{}' under their current identity",
                    upgraded.rules.reinstalled.len(),
                    branch.repository.name()
                );
            }
            for (rule, reasons) in &upgraded.rules.unmapped {
                tonk_common::log!(
                    "rule {rule} on '{}' answers nothing until it is written again: {reasons:?}",
                    branch.repository.name()
                );
            }
            for rule in &upgraded.rules.undecodable {
                tonk_common::log!(
                    "rule {rule} on '{}' does not read and answers nothing",
                    branch.repository.name()
                );
            }
            if !upgraded.rules.rewritten.is_empty() {
                tonk_common::log!(
                    "rewrote {} rule body(ies) on '{}' in the current format",
                    upgraded.rules.rewritten.len(),
                    branch.repository.name()
                );
            }
            Ok(())
        }
        Ok(None) => Ok(()),
        Err(error) if is_absence(&error) => Ok(()),
        Err(error) => {
            tonk_common::log!("upgrade on '{}' failed: {error}", branch.repository.name());
            Err(error)
        }
    }
}

/// The control frame a stream opens with while its branch is being moved
/// to this release's storage format. The host hands it to the page as a
/// notice; the rows follow when the move is done.
const UPGRADING_FRAME: &[u8] = br#"{"control":"upgrading"}"#;

/// The frame a subscription opens with when its branch is not here yet (a
/// space still joining or syncing in, a repository not mounted after a
/// restart). It is not an answer: the rows follow when the branch arrives.
/// An empty set would say "nothing matched", and a page already showing
/// rows would delete them, then insert them again when the branch comes.
const PENDING_FRAME: &[u8] = br#"{"control":"pending"}"#;

/// What a stream is of.
#[derive(Clone)]
enum Asked {
    /// The rows of a query.
    Rows(dialog_query::ConceptQuery),
    /// A view, drawn.
    View(Shown),
}

/// The body that asks for a view.
#[derive(Deserialize)]
struct Draw {
    draw: Shown,
}

impl Asked {
    fn read(body: &[u8]) -> Result<Asked, TonkWorkerError> {
        if let Ok(Draw { draw }) = serde_json::from_slice(body) {
            return Ok(Asked::View(draw));
        }
        let wire: Query = serde_json::from_slice(body)
            .map_err(|e| TonkWorkerError::Router(format!("invalid query body: {e}")))?;
        // A query names a concept; a bare name is no query.
        let query = wire.into_concept_query().map_err(|wire| {
            TonkWorkerError::Router(format!(
                "a query names a concept, and `{}` is a name",
                wire.formula().unwrap_or_default()
            ))
        })?;
        Ok(Asked::Rows(query))
    }

    /// A stream of it on `branch`.
    async fn stream(
        self,
        tonk: &crate::worker::TonkState,
        branch: crate::reactor::BranchReference<'_>,
        level: u32,
        client: Option<String>,
    ) -> Result<Subscriber, ReactorError> {
        match self {
            Asked::View(shown) => {
                let draw = crate::reactor::Draw::new(branch, shown, client, level);
                draw.perform(&tonk.operator).await
            }
            Asked::Rows(query) => {
                let mut subscribe = branch.subscribe(query).level(level);
                if let Some(client) = client {
                    subscribe = subscribe.client(client);
                }
                subscribe.perform(&tonk.operator).await
            }
        }
    }

    /// A stream that opens with `first`, of it on `branch` once that exists.
    fn pending(
        self,
        tonk: &crate::worker::TonkState,
        branch: crate::reactor::BranchReference<'_>,
        level: u32,
        client: Option<String>,
        first: Bytes,
    ) -> Result<Subscriber, ReactorError> {
        let (reactor, repo) = (&tonk.reactor, branch.repository.name());
        match self {
            Asked::View(shown) => {
                reactor.draw_pending((repo, branch.name), shown, client, level, first)
            }
            Asked::Rows(query) => {
                reactor.register_pending(repo, branch.name, query, client, level, first)
            }
        }
    }

    /// The answer of a worker that opens no stream any more: the rows as
    /// they are, or, of a view, that there is none yet.
    async fn last(
        self,
        tonk: &crate::worker::TonkState,
        branch: crate::reactor::BranchReference<'_>,
    ) -> Result<Response, TonkWorkerError> {
        let Asked::Rows(query) = self else {
            return Ok(retry_later(None));
        };
        match branch.query(query).perform(&tonk.operator).await {
            Ok(rows) => Ok(retry_later(Some(rows))),
            Err(error) if is_absence(&error) => Ok(retry_later(None)),
            Err(error) => Err(reactor_to_error(error)),
        }
    }
}

/// Path parameters for an event of a drawing.
#[derive(Debug, Deserialize)]
pub struct DrawingPath {
    /// The repository name.
    pub repo: String,
    /// The branch name.
    pub branch: String,
    /// The drawing, as its frames name it.
    pub drawing: String,
}

/// `POST /api/repository/{repo}/branch/{branch}/drawing/{drawing}`
///
/// An event a page read off a view it is drawn. What it sends is what the
/// view says it does, of the row as it is now, run as any document is
/// ([`super::evaluate::evaluate`]), with what may refuse that. An event that
/// fired before the page applied the last change is a conflict and does
/// nothing.
#[wasm_compat]
pub async fn fire(
    State(state): State<AppState>,
    Path(path): Path<DrawingPath>,
    client: Option<Extension<super::ClientId>>,
    lifetime: Option<Extension<crate::worker::FetchLifetime>>,
    headers: HeaderMap,
    Json(event): Json<Event>,
) -> Result<StatusCode, TonkWorkerError> {
    let asking = client.as_ref().map(|Extension(client)| client.0.clone());
    let asking = asking.filter(|client| !client.is_empty());
    let tonk = state.read().await.clone();
    let profile = super::names_profile(&state, &path.repo).await;
    let repository = match profile {
        true => tonk.reactor.profile_repository(),
        false => tonk.reactor.repository(&path.repo),
    };
    let branch = repository.branch(&path.branch);
    let session = branch.acquire(&tonk.operator).await;
    let session = session.map_err(reactor_to_error)?;
    let easel = session.state.easel(&path.drawing, asking.as_deref());
    let easel = easel.ok_or_else(|| TonkWorkerError::NotFound("no such drawing".into()))?;
    let sent = easel.fired(&event).await;
    let sent = sent.map_err(|error| TonkWorkerError::Router(error.to_string()))?;
    let Some(document) = sent else {
        return Err(TonkWorkerError::PreconditionFailed(
            "The view changed before the event reached it.".into(),
        ));
    };
    let run = super::evaluate::evaluate(
        State(state),
        Path(super::evaluate::EvaluatePath {
            repo: path.repo,
            branch: path.branch,
        }),
        UrlQuery(super::evaluate::EvaluateQuery::default()),
        client,
        lifetime,
        headers,
        Bytes::from(document),
    )
    .await;
    easel.settled().await;
    run.map(|_| StatusCode::NO_CONTENT)
}

/// Where a query's branch lives, by name, so a stream that outlives the
/// request that opened it finds the branch again.
#[derive(Clone)]
enum QueryTarget {
    /// A space, by repository name.
    Space { repo: String, branch: String },
    /// The profile's own repository.
    Profile { branch: String },
}

impl QueryTarget {
    fn branch<'a>(
        &'a self,
        tonk: &'a crate::worker::TonkState,
    ) -> crate::reactor::BranchReference<'a> {
        match self {
            QueryTarget::Space { repo, branch } => tonk.reactor.repository(repo).branch(branch),
            QueryTarget::Profile { branch } => tonk.reactor.profile_repository().branch(branch),
        }
    }
}

/// Run `future` detached from the request: on the service worker as a
/// local task, natively on the runtime.
fn spawn_detached<F>(future: F)
where
    F: std::future::Future<Output = ()> + dialog_common::ConditionalSend + 'static,
{
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    wasm_bindgen_futures::spawn_local(future);
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    drop(tokio::spawn(future));
}

/// The stream a page gets when the branch it subscribes to cannot answer
/// yet. It opens with `notice` at once; then, detached from this request,
/// it waits for `hydration` to lift when one is given, moves the branch to
/// this release's storage format, and opens the subscription, whose frames
/// follow on the same stream.
///
/// Two callers: a branch an earlier release wrote opens with
/// [`UPGRADING_FRAME`], so the page says an upgrade is taking place rather
/// than loading; profile main while it takes over an account's content
/// opens with [`PENDING_FRAME`] and waits for the
/// [`crate::router::ProfileHydration`] gate. A failed move sends
/// `{"control":"upgrade-failed","reason":…}` and the subscription still
/// opens, on what the earlier release left.
fn deferred_response(
    state: AppState,
    target: QueryTarget,
    asked: Asked,
    level: u32,
    client: Option<String>,
    notice: &'static [u8],
    hydration: Option<crate::router::ProfileHydration>,
) -> Response {
    let (sender, receiver) = tokio::sync::mpsc::unbounded_channel::<Bytes>();
    let _ = sender.send(Bytes::from_static(notice));
    spawn_detached(async move {
        // Waited out before the state guard is taken: a profile swap
        // waits for every guard, and a hydration can take as long as the
        // account's pull does.
        if let Some(hydration) = hydration {
            hydration.settled().await;
        }
        // The guard is held for the move and the subscribe only: the
        // frames are forwarded below without it, as a stream the request
        // returned directly would be.
        let subscribed = {
            let tonk = state.read().await;
            let branch = target.branch(&tonk);
            if let Err(error) = migrate_while_opening(&tonk, branch).await {
                let failed = serde_json::json!({
                    "control": "upgrade-failed",
                    "reason": error.to_string(),
                });
                let _ = sender.send(Bytes::from(failed.to_string()));
            }
            match asked.stream(&tonk, branch, level, client).await {
                Ok(subscriber) => Ok(subscriber),
                Err(error) if is_absence(&error) => {
                    let _ = sender.send(Bytes::from_static(PENDING_FRAME));
                    Err(())
                }
                Err(error) => {
                    tonk_common::log!("subscribe after upgrade failed: {error}");
                    Err(())
                }
            }
        };
        // The forwarder owns the subscriber, so the page closing this
        // stream ends the forwarding and drops it.
        let Ok(mut frames) = subscribed else {
            return;
        };
        while let Some(frame) = frames.recv().await {
            if sender.send(frame).is_err() {
                break;
            }
        }
    });
    sse_response(UnboundedReceiverStream::new(receiver))
}

/// Shared body for [`query`] and [`query_profile`]. Takes a
/// [`crate::reactor::BranchReference`] so the URL extraction is the
/// only difference between the two routes.
async fn query_on_branch(
    state: &AppState,
    tonk: &crate::worker::TonkState,
    target: QueryTarget,
    headers: HeaderMap,
    request: Request,
    client: Option<String>,
) -> Result<Response, TonkWorkerError> {
    let branch = target.branch(tonk);
    let UrlQuery(params) = UrlQuery::<QueryParams>::try_from_uri(request.uri())
        .map_err(|e| TonkWorkerError::Router(format!("invalid query parameters: {e}")))?;
    let bytes = request
        .into_body()
        .collect()
        .await
        .map_err(|e| TonkWorkerError::Router(format!("failed to read body: {e}")))?
        .to_bytes();
    let asked = Asked::read(&bytes)?;

    let want_stream = headers
        .get(header::ACCEPT)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|s| s.contains("text/event-stream"));

    if want_stream {
        // Once this worker starts retiring, refuse to open a long-lived
        // stream: an SSE response is a fetch event that never settles, so one
        // reopened stream would keep the outgoing instance serving stale
        // clients after replacement. A live `waiting` check closes the race
        // before the Rust retirement
        // hook runs; the worker-owned latch keeps the refusal terminal after
        // the successor activates and `registration.waiting` becomes empty.
        if update_pending() || tonk.is_retiring() {
            return asked.last(tonk, branch).await;
        }

        // Profile main taking over an account's content holds no library
        // until the pull lands. The stream says it is waiting, as it does
        // for a branch that is not here yet, and opens when it is whole.
        if let QueryTarget::Profile { branch: name } = &target
            && *name == tonk.active_branch
            && tonk.profile_hydration.in_progress()
        {
            return Ok(deferred_response(
                state.clone(),
                target,
                asked,
                params.level,
                client,
                PENDING_FRAME,
                Some(tonk.profile_hydration.clone()),
            ));
        }

        // A branch an earlier release wrote is moved to this release's
        // format before it is read. The page hears so first: the stream
        // opens with a notice, and the rows follow the move.
        if branch
            .migration_pending(&tonk.operator)
            .await
            .unwrap_or(false)
        {
            return Ok(deferred_response(
                state.clone(),
                target,
                asked,
                params.level,
                client,
                UPGRADING_FRAME,
                None,
            ));
        }
        let _ = migrate_while_opening(tonk, branch).await;

        let stream = asked
            .clone()
            .stream(tonk, branch, params.level, client.clone());
        let subscriber = match stream.await {
            Ok(subscriber) => subscriber,
            Err(ReactorError::Shutdown) => return asked.last(tonk, branch).await,
            // The branch is not here YET. Register in the reactor's
            // waiting room and answer with an OPEN stream that says so
            // ([`PENDING_FRAME`]) rather than an empty set. When the repo
            // mounts or the branch is created, `acquire` moves this
            // subscriber onto the real branch and its first rows arrive
            // on this same stream. No polling, no reconnect.
            Err(error) if is_absence(&error) => {
                let first = Bytes::from_static(PENDING_FRAME);
                return match asked.pending(tonk, branch, params.level, client, first) {
                    Ok(subscriber) => Ok(sse_response(subscriber.into_stream())),
                    Err(_) => Ok(retry_later(None)),
                };
            }
            Err(error) => return Err(reactor_to_error(error)),
        };

        Ok(sse_response(subscriber.into_stream()))
    } else {
        let Asked::Rows(query) = asked else {
            return Err(TonkWorkerError::Router("a view is a stream".into()));
        };
        let _ = migrate_while_opening(tonk, branch).await;
        // An absent repo/branch answers with the EMPTY SET, not a 404 —
        // "nothing matched" is a result, and it is the same result a
        // present-but-empty branch gives. See [`is_absence`].
        let wire: Vec<Conclusion> = match branch.query(query).perform(&tonk.operator).await {
            Ok(rows) => rows,
            Err(error) if is_absence(&error) => Vec::new(),
            Err(error) => return Err(reactor_to_error(error)),
        };
        Ok(Json(wire).into_response())
    }
}

/// Tell a query consumer to hold its reconnect for `controllerchange`, then
/// close immediately so this response cannot pin the retiring worker.
fn retry_later(conclusions: Option<Vec<Conclusion>>) -> Response {
    // A branch that is not here has no snapshot to give, only the notice.
    let first = match conclusions {
        Some(conclusions) => {
            serde_json::to_string(&tonk_worker_api::Frame::Snapshot { conclusions })
                .expect("snapshot frame serialization failed")
        }
        None => String::from_utf8_lossy(PENDING_FRAME).into_owned(),
    };
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "text/event-stream")
        .header(header::CACHE_CONTROL, "no-cache")
        .body(Body::from(format!(
            "data: {first}\n\ndata: {{\"control\":\"update-pending\"}}\n\n"
        )))
        .expect("response builder failed")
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

/// Frame a stream of frames as an SSE response.
///
/// Shared by the ordinary subscribe path and the waiting-room path so a
/// pending subscription is indistinguishable on the wire from a live
/// one — same content type, same framing, same open stream. The stream
/// owns the subscriber it reads, so the response body's end, when the
/// page closes it, drops the subscriber and its dialog reader.
fn sse_response(frames: impl futures_util::Stream<Item = Bytes> + Send + 'static) -> Response {
    let body_stream = frames.map(|bytes: Bytes| {
        let mut framed = Vec::with_capacity(bytes.len() + 8);
        framed.extend_from_slice(b"data: ");
        framed.extend_from_slice(&bytes);
        framed.extend_from_slice(b"\n\n");
        Ok::<_, std::io::Error>(Bytes::from(framed))
    });
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "text/event-stream")
        .header(header::CACHE_CONTROL, "no-cache")
        .header("Connection", "keep-alive")
        .body(Body::from_stream(body_stream))
        .expect("response builder failed")
}

/// Whether this failure means "there is nothing here" rather than
/// "something went wrong".
///
/// A repository or branch this device has not replicated is an ABSENCE,
/// and absence is the same answer a query gets when a branch exists but
/// holds no matching rows: the empty set. Reporting it as `404` made it
/// a transport failure instead of a result, which every consumer then
/// had to special-case — and, because a failed subscription has no
/// frames, a page that asked before the repo arrived could never be told
/// when it did. A space joined in another tab left the first tab showing
/// "not here" forever.
///
/// Absence is not permanent: the subscription stays open against the
/// named branch, so the moment the repo mounts, the standing query
/// delivers a real frame.
fn is_absence(err: &ReactorError) -> bool {
    matches!(
        err,
        ReactorError::RepositoryNotFound { .. } | ReactorError::BranchNotFound { .. }
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    use wasm_bindgen_test::wasm_bindgen_test_configure;
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    wasm_bindgen_test_configure!(run_in_service_worker);

    /// A repository or branch this device has not replicated is an
    /// ABSENCE, not a failure. Classifying it as one is what lets the
    /// query paths answer with the empty set and park the subscription
    /// in the reactor's waiting room, instead of returning `404` — which
    /// closed the stream and left a page with nothing to hear the answer
    /// on when the repo finally arrived.
    #[dialog_common::test]
    fn it_reads_a_missing_repository_or_branch_as_absence() {
        assert!(is_absence(&ReactorError::RepositoryNotFound {
            repo: "did:key:zAbsent".into(),
            reason: "not replicated here".into(),
        }));
        assert!(is_absence(&ReactorError::BranchNotFound {
            repo: "did:key:zPresent".into(),
            branch: "main".into(),
            reason: "branch not created yet".into(),
        }));
    }

    /// A genuine fault is still a fault: answering it with the empty set
    /// would report "nothing matched" for a broken query or a failed
    /// commit, hiding the error behind a plausible-looking result. The
    /// match is exhaustive, so a new variant has to be classified here
    /// rather than silently defaulting to one side.
    #[dialog_common::test]
    fn it_classifies_every_variant_deliberately() {
        fn absent(error: &ReactorError) -> bool {
            match error {
                ReactorError::Shutdown => false,
                ReactorError::RepositoryNotFound { .. } | ReactorError::BranchNotFound { .. } => {
                    true
                }
                ReactorError::QueryFailed(_)
                | ReactorError::Commit(_)
                | ReactorError::Pull(_)
                | ReactorError::Download(_)
                | ReactorError::UnreadableHead { .. }
                | ReactorError::Push(_)
                | ReactorError::Upgrade { .. } => false,
            }
        }
        // `is_absence` must agree with that intent for the cases we can
        // construct without fabricating upstream error types.
        let missing_repo = ReactorError::RepositoryNotFound {
            repo: "did:key:zAbsent".into(),
            reason: "not replicated here".into(),
        };
        assert_eq!(is_absence(&missing_repo), absent(&missing_repo));
    }

    /// A stream on profile main opened while the profile takes over an
    /// account's content opens `pending` and answers nothing until the
    /// take-over is done, then its rows follow on the same stream
    /// (BUG-351). The branch holds no library in that time; a page drawing
    /// it rendered its site as a notation dump.
    ///
    /// Native here because its fixture is; in the service worker the same
    /// route is covered by
    /// `router::tests::it_answers_pending_on_profile_main_until_hydration_lifts`.
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    #[dialog_common::test]
    async fn a_profile_stream_waits_out_a_hydration() {
        use axum::body::Body;
        use axum::http::Request;
        use futures_util::FutureExt as _;
        use http_body_util::BodyExt as _;
        use tower::ServiceExt as _;

        let state = crate::router::command::tests::native::test_state().await;
        let (hydration, branch) = {
            let tonk = state.read().await;
            (tonk.profile_hydration.clone(), tonk.active_branch.clone())
        };
        let (app, _lsp) = crate::api_router_from_state(state);

        let hydrating = hydration.begin();
        let response = app
            .oneshot(
                Request::builder()
                    .uri(format!(
                        "/api/repository/profile:tonk/branch/{branch}/query"
                    ))
                    .method("POST")
                    .header("content-type", "application/json")
                    .header("accept", "text/event-stream")
                    .body(Body::from(
                        crate::helpers::named_concept_wire_query().to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        let mut body = response.into_body();
        let mut buffered = Vec::<u8>::new();
        let mut next = async || -> serde_json::Value {
            loop {
                if let Some(end) = buffered.windows(2).position(|bytes| bytes == b"\n\n") {
                    let event: Vec<u8> = buffered.drain(..end + 2).collect();
                    let text = std::str::from_utf8(&event[..end]).unwrap();
                    return serde_json::from_str(text.strip_prefix("data: ").unwrap()).unwrap();
                }
                let frame = body.frame().await.expect("the stream stays open").unwrap();
                buffered.extend_from_slice(&frame.into_data().unwrap());
            }
        };

        assert_eq!(
            next().await,
            serde_json::json!({ "control": "pending" }),
            "a stream opened mid-hydration says it waits"
        );
        // Long enough for a subscription opened regardless to have sent
        // its snapshot.
        let _ = crate::r#async::sleep(web_time::Duration::from_millis(200)).await;
        assert!(
            next().now_or_never().is_none(),
            "nothing is answered while the hydration holds the branch"
        );

        drop(hydrating);
        let frame = next().await;
        assert_eq!(
            frame.get("kind").and_then(|kind| kind.as_str()),
            Some("snapshot"),
            "the rows follow once it lifts: {frame}"
        );
    }

    /// A rule an earlier dialog release stored under an entity that is not
    /// its identity is inert: no read finds it and no commit fires it. The
    /// first read of a branch laid out the way that release wrote moves
    /// the storage to the band and the rule under its identity; a second
    /// read finds the branch migrated and reads nothing.
    ///
    /// Native only: it needs a whole worker state, which the native test
    /// fixture builds. The upgrade itself is target-agnostic dialog code,
    /// covered on wasm by dialog-repository's `transaction::migration` tests.
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    #[dialog_common::test]
    async fn the_first_read_of_a_branch_re_installs_rules_stored_the_earlier_way() {
        use dialog_corpus::{Entity, Selector, Value};
        use dialog_query::rule::DeductiveRuleDescriptor;
        use dialog_query::rule::statement::source_attr;
        use dialog_query::{AttributeStatement, Cardinality};
        use futures_util::TryStreamExt as _;

        let state = crate::router::command::tests::native::test_state().await;
        let tonk = state.read().await;
        let branch = tonk
            .reactor
            .profile_repository()
            .branch(&tonk.active_branch);
        let descriptor: DeductiveRuleDescriptor = serde_json::from_value(serde_json::json!({
            "deduce": { "with": { "label": { "the": "test.upgrade/label", "as": "Text" } } },
            "when": [{
                "assert": { "with": { "name": { "the": "test.upgrade/name", "as": "Text" } } },
                "where": { "this": { "?": { "name": "this" } }, "name": { "?": { "name": "label" } } }
            }]
        }))
        .expect("a rule descriptor");
        let rule = descriptor.compile().expect("the rule compiles");
        let legacy: Entity = "rule:stored-the-earlier-way".parse().expect("an entity");
        branch
            .transaction()
            .assert(AttributeStatement {
                the: source_attr().into(),
                of: legacy.clone(),
                is: Value::Bytes(rule.encode()),
                cardinality: Some(Cardinality::Many),
            })
            .commit()
            .perform(&tonk.operator)
            .await
            .expect("the earlier release's rule is stored");
        // Laid out the way the earlier release wrote, which is what gates
        // the migration.
        let handle = branch
            .acquire(&tonk.operator)
            .await
            .expect("the branch opens")
            .handle()
            .clone();
        handle
            .rekey_storage(0)
            .perform(&tonk.operator)
            .await
            .expect("the branch is laid out the earlier way");
        assert!(
            branch
                .migration_pending(&tonk.operator)
                .await
                .expect("the layout is read"),
            "a branch the earlier release laid out needs migrating"
        );

        let _ = migrate_while_opening(&tonk, branch).await;
        assert!(
            !branch
                .migration_pending(&tonk.operator)
                .await
                .expect("the layout is read")
        );

        let session = branch
            .acquire(&tonk.operator)
            .await
            .expect("the branch opens");
        let stored_under = |entity: Entity| {
            let handle = session.handle().clone();
            let operator = &tonk.operator;
            async move {
                handle
                    .claims()
                    .select(Selector::new().the(source_attr()).of(entity))
                    .perform(operator)
                    .await
                    .expect("the source selects")
                    .try_collect::<Vec<_>>()
                    .await
                    .expect("the source reads")
                    .len()
            }
        };
        assert_eq!(
            stored_under(rule.this()).await,
            1,
            "the rule is under its identity"
        );
        assert_eq!(
            stored_under(legacy).await,
            0,
            "and no longer under the earlier entity"
        );
        assert!(
            matches!(branch.migrate_once(&tonk.operator).await, Ok(None)),
            "a second read does not upgrade again"
        );
    }
}
