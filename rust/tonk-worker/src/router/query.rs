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

use ::axum::Json;
use ::axum::body::{Body, Bytes};
use ::axum::extract::{Path, Query as UrlQuery, Request, State};
use ::axum::http::{HeaderMap, StatusCode, header};
use ::axum::response::{IntoResponse, Response};
use http_body_util::BodyExt as _;
use serde::Deserialize;
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
use tokio::sync::oneshot;
use tokio_stream::StreamExt as _;
use tokio_stream::wrappers::UnboundedReceiverStream;
use tonk_handler_macros::wasm_compat;

use crate::reactor::{Conclusion, Query, ReactorError};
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
    query: dialog_query::ConceptQuery,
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
            let mut subscribe = branch.subscribe(query.clone()).level(level);
            if let Some(client) = client.clone() {
                subscribe = subscribe.client(client);
            }
            match subscribe.perform(&tonk.operator).await {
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
    // Demo (notation tour): a "Watch live" view cell subscribes here with
    // a notation body instead of a concept query; its stream is the
    // driver's frames rather than rows.
    if let Some(cell) = super::notation_tour::live_request(&bytes) {
        let session = branch
            .acquire(&tonk.operator)
            .await
            .map_err(reactor_to_error)?;
        let frames =
            super::notation_tour::live_frames(tonk.clone(), session.handle().clone(), cell)
                .map_err(TonkWorkerError::Router)?;
        return Ok(sse_response(UnboundedReceiverStream::new(frames)));
    }
    let wire: Query = serde_json::from_slice(&bytes)
        .map_err(|e| TonkWorkerError::Router(format!("invalid query body: {e}")))?;

    let want_stream = headers
        .get(header::ACCEPT)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|s| s.contains("text/event-stream"));

    // A query names a concept; a bare name is no query.
    let query = wire.into_concept_query().map_err(|wire| {
        TonkWorkerError::Router(format!(
            "a query names a concept, and `{}` is a name",
            wire.formula().unwrap_or_default()
        ))
    })?;

    if want_stream {
        // Once this worker starts retiring, refuse to open a long-lived
        // stream: an SSE response is a fetch event that never settles, so one
        // reopened stream would keep the outgoing instance serving stale
        // clients after replacement. A live `waiting` check closes the race
        // before the Rust retirement
        // hook runs; the worker-owned latch keeps the refusal terminal after
        // the successor activates and `registration.waiting` becomes empty.
        if update_pending() || tonk.is_retiring() {
            let snapshot = match branch.query(query.clone()).perform(&tonk.operator).await {
                Ok(rows) => Some(rows),
                Err(error) if is_absence(&error) => None,
                Err(error) => return Err(reactor_to_error(error)),
            };
            return Ok(retry_later(snapshot));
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
                query,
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
                query,
                params.level,
                client,
                UPGRADING_FRAME,
                None,
            ));
        }
        let _ = migrate_while_opening(tonk, branch).await;

        let mut subscribe = branch.subscribe(query.clone()).level(params.level);
        if let Some(client) = client.clone() {
            subscribe = subscribe.client(client);
        }
        let subscriber = match subscribe.perform(&tonk.operator).await {
            Ok(subscriber) => subscriber,
            Err(ReactorError::Shutdown) => {
                let snapshot = match branch.query(query).perform(&tonk.operator).await {
                    Ok(rows) => Some(rows),
                    Err(error) if is_absence(&error) => None,
                    Err(error) => return Err(reactor_to_error(error)),
                };
                return Ok(retry_later(snapshot));
            }
            // The branch is not here YET. Register in the reactor's
            // waiting room and answer with an OPEN stream that says so
            // ([`PENDING_FRAME`]) rather than an empty set. When the repo
            // mounts or the branch is created, `acquire` moves this
            // subscriber onto the real branch and its first rows arrive
            // on this same stream. No polling, no reconnect.
            Err(error) if is_absence(&error) => {
                return match tonk.reactor.register_pending(
                    branch.repository.name(),
                    branch.name,
                    query,
                    client,
                    params.level,
                    Bytes::from_static(PENDING_FRAME),
                ) {
                    Ok(subscriber) => Ok(sse_response(subscriber.into_stream())),
                    Err(_) => Ok(retry_later(None)),
                };
            }
            Err(error) => return Err(reactor_to_error(error)),
        };

        Ok(sse_response(subscriber.into_stream()))
    } else {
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
    /// The test plants what the earlier release left as a foreign writer
    /// would, because this release refuses to write it.
    ///
    /// Native only: it needs a whole worker state, which the native test
    /// fixture builds. The upgrade itself is target-agnostic dialog code,
    /// covered on wasm by dialog-repository's `transaction::migration` tests.
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    #[dialog_common::test]
    async fn the_first_read_of_a_branch_re_installs_rules_stored_the_earlier_way() {
        use dialog_corpus::history::Version;
        use dialog_corpus::{Datum, Entity, Fact, Selector, State, Value, fact_index_keys};
        use dialog_query::rule::DeductiveRuleDescriptor;
        use dialog_query::rule::statement::source_attr;
        use dialog_search_tree::Manifest;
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
        // This release refuses to commit a rule body under an entity that
        // is not its identity, so the body is planted the way a foreign
        // writer leaves it: as raw index entries, written past every check
        // a commit makes. A branch the earlier release wrote, or one synced
        // from it, holds the same entries.
        let handle = branch
            .acquire(&tonk.operator)
            .await
            .expect("the branch opens")
            .handle()
            .clone();
        let planted = Fact {
            the: source_attr(),
            of: legacy.clone(),
            is: Value::Bytes(rule.encode()),
            cause: None,
        };
        let head = handle.revision().expect("the branch has a head").version();
        let mut datum = Datum::for_fact(&planted);
        datum.absorb_versions([&Version::new(head.origin, head.edition.successor())]);
        let (entity, attribute, value) = fact_index_keys(&planted, &Manifest::default());
        handle
            .commit_entries(
                [entity, attribute, value]
                    .into_iter()
                    .map(|key| (key, State::Added(datum.clone())))
                    .collect(),
            )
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

    /// A rule dialog 0.5.0 installed still derives once this release
    /// opens the space. 0.5.0 already laid its tree out under the number
    /// band, so no storage migration is pending, yet it stored a rule
    /// that binds an optional field to a variable used once under an
    /// identity this release no longer gives it (dialog-db/dialog-db#932):
    /// read as it stands, such a rule is inert until `upgrade_rules`
    /// re-installs it. `profile.yaml`'s "An onboarding account a real one
    /// replaced is retired" is one: it reads `account/onboarding`'s
    /// optional `retired-at`.
    ///
    /// The rule is the one dialog captured from 0.5.0
    /// (`fixtures/dialog-v0.5.0-optional-bound-once.json`, copied from
    /// dialog's `v0.5.0-optional.json`): `account.view/name` of every
    /// account, its optional `retired-at` bound to a variable nothing else
    /// reads. Its facts are planted as 0.5.0 left them, as a foreign
    /// writer would, since this release refuses to write a rule body
    /// under an entity that is not its identity.
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    #[dialog_common::test]
    async fn a_rule_dialog_0_5_0_installed_still_derives_once_the_space_is_opened() {
        use dialog_corpus::history::Version;
        use dialog_corpus::{Datum, Entity, Fact, State, Value, fact_index_keys};
        use dialog_query::query::Output as _;
        use dialog_query::{ConceptConclusion, ConceptQuery, Parameters, Term};
        use dialog_search_tree::Manifest;

        const FIXTURE: &str = include_str!("fixtures/dialog-v0.5.0-optional-bound-once.json");
        let fixture: serde_json::Value = serde_json::from_str(FIXTURE).expect("the fixture parses");
        let unhex = |text: &str| -> Vec<u8> {
            (0..text.len())
                .step_by(2)
                .map(|at| u8::from_str_radix(&text[at..at + 2], 16).expect("hex"))
                .collect()
        };
        let facts: Vec<Fact> = fixture["facts"]
            .as_array()
            .expect("captured facts")
            .iter()
            .map(|fact| {
                let is = &fact["is"];
                let is = if let Some(bytes) = is["bytes"].as_str() {
                    Value::Bytes(unhex(bytes))
                } else {
                    Value::Entity(
                        is["entity"]
                            .as_str()
                            .expect("an entity or bytes")
                            .parse()
                            .expect("an entity"),
                    )
                };
                Fact {
                    the: fact["the"]
                        .as_str()
                        .expect("an attribute")
                        .parse()
                        .expect("an attribute"),
                    of: fact["of"]
                        .as_str()
                        .expect("an entity")
                        .parse()
                        .expect("an entity"),
                    is,
                    cause: None,
                }
            })
            .collect();
        let stored: Entity = fixture["entity"]
            .as_str()
            .expect("the entity 0.5.0 stored it under")
            .parse()
            .expect("an entity");

        let state = crate::router::command::tests::native::test_state().await;
        let tonk = state.read().await;
        let branch = tonk
            .reactor
            .profile_repository()
            .branch(&tonk.active_branch);
        // Alice, retired, and bob, not: the rule derives a name for both.
        let alice: Entity = "id:alice".parse().expect("an entity");
        let bob: Entity = "id:bob".parse().expect("an entity");
        branch
            .transaction()
            .assert(
                dialog_query::the!("account/name")
                    .of(alice.clone())
                    .is("alice".to_string()),
            )
            .assert(
                dialog_query::the!("account/retired-at")
                    .of(alice)
                    .is("2026".to_string()),
            )
            .assert(
                dialog_query::the!("account/name")
                    .of(bob)
                    .is("bob".to_string()),
            )
            .commit()
            .perform(&tonk.operator)
            .await
            .expect("the accounts are stored");

        let handle = branch
            .acquire(&tonk.operator)
            .await
            .expect("the branch opens")
            .handle()
            .clone();
        let head = handle.revision().expect("the branch has a head").version();
        let version = Version::new(head.origin, head.edition.successor());
        let manifest = Manifest::default();
        let mut entries = Vec::new();
        for fact in &facts {
            let mut datum = Datum::for_fact(fact);
            datum.absorb_versions([&version]);
            let (entity, attribute, value) = fact_index_keys(fact, &manifest);
            for key in [entity, attribute, value] {
                entries.push((key, State::Added(datum.clone())));
            }
        }
        handle
            .commit_entries(entries)
            .perform(&tonk.operator)
            .await
            .expect("0.5.0's rule is stored as 0.5.0 left it");
        assert!(
            !branch
                .migration_pending(&tonk.operator)
                .await
                .expect("the layout is read"),
            "0.5.0 laid the tree out the way this release does"
        );

        let _ = migrate_while_opening(&tonk, branch).await;

        let session = branch
            .acquire(&tonk.operator)
            .await
            .expect("the branch opens");
        let mut terms = Parameters::new();
        terms.insert("this".into(), Term::var("this"));
        terms.insert("name".into(), Term::var("name"));
        let rows: Vec<ConceptConclusion> = session
            .handle()
            .query()
            .select(ConceptQuery {
                predicate: serde_json::from_value(serde_json::json!({ "with": {
                    "name": { "the": "account.view/name", "as": "text:" }
                } }))
                .expect("a concept"),
                terms,
            })
            .perform(&tonk.operator)
            .try_vec()
            .await
            .expect("the view reads");
        let mut names: Vec<String> = rows
            .iter()
            .filter_map(|row| match row.source().value_of("name") {
                Some(Value::String(name)) => Some(name.clone()),
                _ => None,
            })
            .collect();
        names.sort();
        assert_eq!(
            names,
            vec!["alice".to_owned(), "bob".to_owned()],
            "the rule 0.5.0 installed under {stored} derives for every account"
        );
    }
}
