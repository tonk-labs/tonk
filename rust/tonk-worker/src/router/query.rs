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
            report_rules(branch.repository.name(), &upgraded);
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

/// Re-install the rules a pull just brought under an identity an earlier
/// dialog release gave them (see
/// [`crate::reactor::BranchReference::upgrade_pulled_rules`]). Call it
/// after a pull that moved the head. What moved, or was left inert, is
/// logged; nothing fails the pull.
pub(super) async fn upgrade_pulled_rules(
    tonk: &crate::worker::TonkState,
    branch: crate::reactor::BranchReference<'_>,
) {
    match branch.upgrade_pulled_rules(&tonk.operator).await {
        Ok(Some(upgraded)) => report_rules(branch.repository.name(), &upgraded),
        Ok(None) => {}
        Err(error) if is_absence(&error) => {}
        Err(error) => tonk_common::log!(
            "rule upgrade after a pull on '{}' failed: {error}",
            branch.repository.name()
        ),
    }
}

/// Log what an upgrade did to `repository`'s rules, and what it left: a
/// rule it could not decode or rewrite stays inert, and says so here.
fn report_rules(repository: &str, upgraded: &crate::reactor::Upgraded) {
    let rules = &upgraded.rules;
    if !rules.reinstalled.is_empty() {
        tonk_common::log!(
            "re-installed {} rule(s) on '{repository}' under their current identity",
            rules.reinstalled.len()
        );
    }
    if !rules.rewritten.is_empty() {
        tonk_common::log!(
            "rewrote {} rule body(ies) on '{repository}' in the current format",
            rules.rewritten.len()
        );
    }
    for rule in &rules.undecodable {
        tonk_common::log!(
            "rule {rule} on '{repository}' does not decode on this release; it stays inert"
        );
    }
    for (rule, why) in &rules.unmapped {
        tonk_common::log!(
            "rule {rule} on '{repository}' has no rewriting with the same meaning ({why:?}); it stays inert"
        );
    }
    if let Some(reason) = &upgraded.rules_failed {
        tonk_common::log!(
            "rule upgrade on '{repository}' failed: {reason}; its rules stand as stored"
        );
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
        let frames = super::notation_tour::live_frames(
            tonk.clone(),
            session,
            branch.repository.name().to_owned(),
            branch.name.to_owned(),
            cell,
        )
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
pub(crate) mod tests {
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

    /// What a rule an earlier dialog release installed left in storage:
    /// the entity it stored the rule under, and the facts it wrote, read
    /// from a capture (`fixtures/*.json`).
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    pub(crate) fn captured(fixture: &str) -> (dialog_corpus::Entity, Vec<dialog_corpus::Fact>) {
        use dialog_corpus::{Fact, Value};
        let fixture: serde_json::Value = serde_json::from_str(fixture).expect("the fixture parses");
        let unhex = |text: &str| -> Vec<u8> {
            (0..text.len())
                .step_by(2)
                .map(|at| u8::from_str_radix(&text[at..at + 2], 16).expect("hex"))
                .collect()
        };
        let facts = fixture["facts"]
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
        let stored = fixture["entity"]
            .as_str()
            .expect("the entity the release stored it under")
            .parse()
            .expect("an entity");
        (stored, facts)
    }

    /// The rule this release reads a captured body as: the deductive rule
    /// its `dialog.rule/source` decodes to, under its identity here.
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    pub(crate) fn decoded(facts: &[dialog_corpus::Fact]) -> dialog_query::DeductiveRule {
        facts
            .iter()
            .find_map(|fact| match &fact.is {
                dialog_corpus::Value::Bytes(body)
                    if fact.the.to_string() == "dialog.rule/source" =>
                {
                    Some(dialog_query::DeductiveRule::decode(body).expect("the body decodes"))
                }
                _ => None,
            })
            .expect("the capture holds the rule's body")
    }

    /// Write `facts` on `handle` the way an earlier release left them, as a
    /// foreign writer would: as raw index entries, past every check a
    /// commit makes. This release refuses to commit a rule body under an
    /// entity that is not its identity, which is what an earlier release's
    /// rule is.
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    pub(crate) async fn plant(
        handle: &dialog_repository::Branch,
        operator: &crate::worker::DefaultOperator,
        facts: &[dialog_corpus::Fact],
    ) {
        use dialog_corpus::history::Version;
        use dialog_corpus::{Datum, State, fact_index_keys};
        let head = handle.revision().expect("the branch has a head").version();
        let version = Version::new(head.origin, head.edition.successor());
        let manifest = dialog_search_tree::Manifest::default();
        let mut entries = Vec::new();
        for fact in facts {
            let mut datum = Datum::for_fact(fact);
            datum.absorb_versions([&version]);
            let (entity, attribute, value) = fact_index_keys(fact, &manifest);
            for key in [entity, attribute, value] {
                entries.push((key, State::Added(datum.clone())));
            }
        }
        handle
            .commit_entries(entries)
            .perform(operator)
            .await
            .expect("the earlier release's rule is stored as it left it");
    }

    /// Every value of `field` that `concept` holds on `handle`, sorted.
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    pub(crate) async fn values_of(
        handle: &dialog_repository::Branch,
        operator: &crate::worker::DefaultOperator,
        concept: dialog_query::ConceptDescriptor,
        field: &str,
    ) -> Vec<String> {
        use dialog_query::query::Output as _;
        use dialog_query::{ConceptConclusion, ConceptQuery, Parameters, Term};
        let mut terms = Parameters::new();
        terms.insert("this".into(), Term::var("this"));
        terms.insert(field.into(), Term::var(field));
        let rows: Vec<ConceptConclusion> = handle
            .query()
            .select(ConceptQuery {
                predicate: concept,
                terms,
            })
            .perform(operator)
            .try_vec()
            .await
            .expect("the concept reads");
        let mut values: Vec<String> = rows
            .iter()
            .filter_map(|row| row.source().value_of(field))
            .map(|value| match value {
                dialog_corpus::Value::String(text) => text.clone(),
                dialog_corpus::Value::Entity(entity) => entity.to_string(),
                other => format!("{other:?}"),
            })
            .collect();
        values.sort();
        values
    }

    /// `account.view/name`, the concept the captured
    /// `optional_bound_once` rule concludes.
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    pub(crate) fn account_view() -> dialog_query::ConceptDescriptor {
        serde_json::from_value(serde_json::json!({ "with": {
            "name": { "the": "account.view/name", "as": "text:" }
        } }))
        .expect("a concept")
    }

    /// The rule dialog captured from 0.5.0 that binds an optional field
    /// once: `account.view/name` of every account, its `retired-at` bound
    /// to a variable nothing else reads.
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    pub(crate) const BOUND_ONCE: &str =
        include_str!("fixtures/dialog-v0.5.0-optional-bound-once.json");

    /// `the` of `of` is `is`, cardinality one.
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    pub(crate) fn statement(
        of: &str,
        the: &str,
        is: dialog_corpus::Value,
    ) -> dialog_query::AttributeStatement {
        dialog_query::AttributeStatement {
            the: the
                .parse::<dialog_corpus::Relation>()
                .expect("an attribute")
                .into(),
            of: of.parse().expect("an entity"),
            is,
            cause: None,
            cardinality: Some(dialog_query::Cardinality::One),
        }
    }

    /// Alice, retired, and bob, not, as `account/name` and
    /// `account/retired-at`: the captured rule derives a name for both.
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    pub(crate) fn accounts() -> Vec<dialog_query::AttributeStatement> {
        let fact = |of: &str, the: &str, is: &str| {
            statement(of, the, dialog_corpus::Value::String(is.to_owned()))
        };
        vec![
            fact("id:alice", "account/name", "alice"),
            fact("id:alice", "account/retired-at", "2026"),
            fact("id:bob", "account/name", "bob"),
        ]
    }

    /// A rule dialog 0.5.0 installed still derives once this release
    /// opens the space. 0.5.0 already laid its tree out under the number
    /// band, so no storage migration is pending, yet it stored a rule
    /// that binds an optional field to a variable used once under an
    /// identity this release no longer gives it (dialog-db/dialog-db#932):
    /// read as it stands, such a rule is inert until `upgrade_rules`
    /// re-installs it.
    ///
    /// The rule is the one dialog captured from 0.5.0
    /// (`fixtures/dialog-v0.5.0-optional-bound-once.json`, copied from
    /// dialog's `v0.5.0-optional.json`). Its facts are planted as 0.5.0
    /// left them, then the reactor lets go of the branch, as a process
    /// that starts on the space holds nothing of it.
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    #[dialog_common::test]
    async fn a_rule_dialog_0_5_0_installed_still_derives_once_the_space_is_opened() {
        let (stored, facts) = captured(BOUND_ONCE);
        let current = decoded(&facts).this();
        assert_ne!(current, stored, "#932 moved the rule's identity");

        let state = crate::router::command::tests::native::test_state().await;
        let tonk = state.read().await;
        let branch = tonk
            .reactor
            .profile_repository()
            .branch(&tonk.active_branch);
        accounts()
            .into_iter()
            .fold(branch.transaction(), |transaction, fact| {
                transaction.assert(fact)
            })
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
        plant(&handle, &tonk.operator, &facts).await;
        assert!(
            !branch
                .migration_pending(&tonk.operator)
                .await
                .expect("the layout is read"),
            "0.5.0 laid the tree out the way this release does"
        );

        // A process that starts on the space: the reactor holds nothing of
        // the branch yet, as after a restart.
        tonk.reactor.evict(tonk.reactor.profile_key());
        let opened = branch
            .migrate_once(&tonk.operator)
            .await
            .expect("the open does not fail")
            .expect("the open re-installs the rule");
        assert_eq!(
            opened.rules.reinstalled,
            vec![(stored.clone(), current.clone())],
            "the re-install is reported once, from the entity 0.5.0 gave it to its identity"
        );
        assert!(opened.storage.is_none(), "no storage moved");
        assert!(opened.rules.undecodable.is_empty(), "{opened:?}");
        assert!(opened.rules.unmapped.is_empty(), "{opened:?}");
        assert!(opened.rules_failed.is_none(), "{opened:?}");
        assert!(
            branch
                .migrate_once(&tonk.operator)
                .await
                .expect("a second open does not fail")
                .is_none(),
            "a second open in the same process does not upgrade again"
        );

        let handle = branch
            .acquire(&tonk.operator)
            .await
            .expect("the branch opens")
            .handle()
            .clone();
        assert_eq!(
            values_of(&handle, &tonk.operator, account_view(), "name").await,
            vec!["alice".to_owned(), "bob".to_owned()],
            "the rule 0.5.0 installed under {stored} derives for every account"
        );

        // A later process opens the space again: the upgrade runs, finds
        // every rule under its identity, and commits nothing.
        let head = handle.revision();
        tonk.reactor.evict(tonk.reactor.profile_key());
        migrate_while_opening(&tonk, branch)
            .await
            .expect("a fresh open does not fail");
        assert_eq!(
            branch
                .acquire(&tonk.operator)
                .await
                .expect("the branch opens")
                .handle()
                .revision(),
            head,
            "a fresh open of an upgraded space writes nothing"
        );
    }

    /// `profile.yaml`'s "An onboarding account a real one replaced is
    /// retired", as 0.5.0 stored it, still derives once this release opens
    /// the space. Its premise binds `account/onboarding`'s optional
    /// `retired-at` to `?retired`, which nothing else reads, so #932 gave
    /// it another identity. The capture
    /// (`fixtures/profile-retired-onboarding-v0.5.0.json`) is what tonk
    /// main on dialog 0.5.0 writes installing the rule.
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    #[dialog_common::test]
    async fn the_profile_rule_retiring_an_onboarding_account_survives_the_upgrade() {
        let (stored, facts) = captured(include_str!(
            "fixtures/profile-retired-onboarding-v0.5.0.json"
        ));
        let rule = decoded(&facts);
        assert_ne!(rule.this(), stored, "#932 moved the rule's identity");

        // A space, which holds core and not the profile library, so the
        // rule this release installs from `profile.yaml` is not here.
        let state = crate::router::command::tests::native::test_state().await;
        let key = crate::router::repository::create_space_inner(&state, "0.5.0 profile rule", None)
            .await
            .expect("the space creates");
        let tonk = state.read().await;
        let branch = tonk
            .reactor
            .repository(&key)
            .branch(crate::router::repository::CONTENT_BRANCH);
        // An onboarding account a real one replaced: minted, then retired.
        let fact = |the: &str, is: u128| {
            statement("id:onboarding", the, dialog_corpus::Value::UnsignedInt(is))
        };
        branch
            .transaction()
            .assert(fact("xyz.tonk.account/onboarding-minted-at", 1))
            .assert(fact("xyz.tonk.account/onboarding-retired-at", 2))
            .commit()
            .perform(&tonk.operator)
            .await
            .expect("the account is stored");
        let handle = branch
            .acquire(&tonk.operator)
            .await
            .expect("the branch opens")
            .handle()
            .clone();
        plant(&handle, &tonk.operator, &facts).await;
        // The rule's one field, `xyz.tonk.account/status`, read under the
        // name `status`.
        let field = serde_json::to_value(rule.conclusion()).expect("a concept serializes")["with"]
            .as_object()
            .and_then(|with| with.values().next())
            .expect("the conclusion has a field")
            .clone();
        let status: dialog_query::ConceptDescriptor =
            serde_json::from_value(serde_json::json!({ "with": { "status": field } }))
                .expect("a concept");
        assert_eq!(
            values_of(&handle, &tonk.operator, status.clone(), "status").await,
            Vec::<String>::new(),
            "as 0.5.0 stored it, the rule derives nothing here"
        );

        tonk.reactor.evict(&key);
        let opened = branch
            .migrate_once(&tonk.operator)
            .await
            .expect("the open does not fail")
            .expect("the open re-installs the rule");
        // Re-installed from the entity 0.5.0 gave it. The identity it lands
        // under is the upgrade's rewriting of the format 0.5.0 wrote, which
        // need not be what decoding the body alone gives.
        assert_eq!(
            opened
                .rules
                .reinstalled
                .iter()
                .map(|(from, _)| from.clone())
                .collect::<Vec<_>>(),
            vec![stored],
            "{opened:?}"
        );
        assert!(opened.rules.unmapped.is_empty(), "{opened:?}");
        let handle = branch
            .acquire(&tonk.operator)
            .await
            .expect("the branch opens")
            .handle()
            .clone();
        assert_eq!(
            values_of(&handle, &tonk.operator, status, "status").await,
            vec!["case:retired".to_owned()],
            "the account reads as retired"
        );

        // The rule it lands as is the one a fresh install of `profile.yaml`
        // writes on this release (the test state installed the library on
        // its profile): an upgraded space and a new one hold one rule.
        let profile = tonk
            .reactor
            .profile_repository()
            .branch(&tonk.active_branch)
            .acquire(&tonk.operator)
            .await
            .expect("the profile opens")
            .handle()
            .clone();
        let sources: Vec<dialog_corpus::Fact> = futures_util::TryStreamExt::try_collect(
            profile
                .claims()
                .select(
                    dialog_corpus::Selector::new()
                        .the(dialog_query::rule::statement::source_attr()),
                )
                .to_owned()
                .perform(&tonk.operator)
                .await
                .expect("the sources select"),
        )
        .await
        .expect("the sources read");
        let fresh: Vec<dialog_corpus::Entity> = sources
            .iter()
            .filter_map(|fact| match &fact.is {
                dialog_corpus::Value::Bytes(body) => dialog_query::DeductiveRule::decode(body).ok(),
                _ => None,
            })
            .filter(|rule| {
                serde_json::to_string(rule)
                    .unwrap_or_default()
                    .contains("\"is\":\"case:retired\"")
            })
            .map(|rule| rule.this())
            .collect();
        assert_eq!(
            fresh,
            vec![opened.rules.reinstalled[0].1.clone()],
            "the upgrade re-installs the rule a fresh install writes"
        );
    }

    /// A rule body this release cannot read, left by an earlier writer,
    /// does not keep the space from opening or from being written: the
    /// upgrade reports it as undecodable and leaves it inert, and the open
    /// goes on.
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    #[dialog_common::test]
    async fn a_rule_body_no_release_reads_leaves_the_open_working() {
        let unreadable: dialog_corpus::Entity = "rule:not-a-rule-any-release-reads"
            .parse()
            .expect("an entity");
        let state = crate::router::command::tests::native::test_state().await;
        let tonk = state.read().await;
        let branch = tonk
            .reactor
            .profile_repository()
            .branch(&tonk.active_branch);
        let handle = branch
            .acquire(&tonk.operator)
            .await
            .expect("the branch opens")
            .handle()
            .clone();
        plant(
            &handle,
            &tonk.operator,
            &[dialog_corpus::Fact {
                the: dialog_query::rule::statement::source_attr(),
                of: unreadable.clone(),
                is: dialog_corpus::Value::Bytes(vec![0xff, 0x00, 0x13]),
                cause: None,
            }],
        )
        .await;

        tonk.reactor.evict(tonk.reactor.profile_key());
        let opened = branch
            .migrate_once(&tonk.operator)
            .await
            .expect("the open does not fail")
            .expect("the open reports the body it could not read");
        assert_eq!(opened.rules.undecodable, vec![unreadable], "{opened:?}");
        assert!(opened.rules.reinstalled.is_empty(), "{opened:?}");
        assert!(opened.rules_failed.is_none(), "{opened:?}");
        migrate_while_opening(&tonk, branch)
            .await
            .expect("the worker's open does not fail");
        accounts()
            .into_iter()
            .fold(branch.transaction(), |transaction, fact| {
                transaction.assert(fact)
            })
            .commit()
            .perform(&tonk.operator)
            .await
            .expect("the branch is still written");
    }

    /// Two openers of one space at once, as two tabs over one worker: the
    /// branch's transactor lock serialises them, the first re-installs the
    /// rule and the second finds the upgrade claimed. One commit.
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    #[dialog_common::test]
    async fn two_openers_at_once_upgrade_the_rules_once() {
        let (stored, facts) = captured(BOUND_ONCE);
        let state = crate::router::command::tests::native::test_state().await;
        let tonk = state.read().await;
        let branch = tonk
            .reactor
            .profile_repository()
            .branch(&tonk.active_branch);
        let handle = branch
            .acquire(&tonk.operator)
            .await
            .expect("the branch opens")
            .handle()
            .clone();
        plant(&handle, &tonk.operator, &facts).await;
        tonk.reactor.evict(tonk.reactor.profile_key());
        let before = handle.revision();

        let (first, second) = futures_util::join!(
            branch.migrate_once(&tonk.operator),
            branch.migrate_once(&tonk.operator)
        );
        let upgraded: Vec<_> = [first, second]
            .into_iter()
            .filter_map(|opened| opened.expect("an open does not fail"))
            .collect();
        assert_eq!(upgraded.len(), 1, "one of the two upgrades: {upgraded:?}");
        assert_eq!(
            upgraded[0].rules.reinstalled.len(),
            1,
            "it re-installs the rule stored under {stored}"
        );
        let after = branch
            .acquire(&tonk.operator)
            .await
            .expect("the branch opens")
            .handle()
            .revision();
        assert_ne!(after, before, "the upgrade committed");
        assert_eq!(
            after.as_ref().map(|head| head.version().edition),
            before
                .as_ref()
                .map(|head| head.version().edition.successor()),
            "with one commit"
        );
    }
}
