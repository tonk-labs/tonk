//! `POST /api/repository/{repo}/branch/{branch}/view`: a view a page draws.
//!
//! The page names a concept, a view of it and an entity ([`ViewRequest`]).
//! The answer is a stream of server-sent events for as long as the page
//! shows it: what draws the view, then what each change of the branch does
//! to it ([`tonk_document::Frame`]), and the notices `/query` gives of a
//! branch that is not here yet or is being upgraded. The worker keeps the
//! view; the page applies what it is sent, and knows no rule.
//!
//! `POST .../view/rows` says which entity each row of a drawing is of, for a
//! page that is being inspected ([`RowsRequest`]).
//!
//! `POST .../view/fired` sends an event back ([`Event`]). What it
//! changed goes on the stream alone, so that the page applies everything in
//! one order; the answer says how far the page has to be to have seen it.

use std::collections::HashMap;
use std::sync::Arc;

use ::axum::Json;
use ::axum::body::Bytes;
use ::axum::extract::{Extension, Path, State};
use ::axum::http::StatusCode;
use ::axum::response::{IntoResponse, Response};
use dialog_corpus::Changes;
use dialog_html::wire::VERSION;
use dialog_query::{
    AttributeDescriptor, Cardinality, ConceptDescriptor, ConceptQuery, Parameters, Relation, Term,
};
use dialog_repository::Effect;
use futures_util::future::{Either, select};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc::{UnboundedSender, unbounded_channel};
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
use tokio::sync::oneshot;
use tokio_stream::wrappers::UnboundedReceiverStream;
use tonk_document::{Ask, Document, DrawnRow, Event, Frame, View};
use tonk_handler_macros::wasm_compat;
use web_time::Duration;

use super::query::{
    PENDING_FRAME, QueryPath, QueryTarget, UPGRADING_FRAME, is_absence, move_when_reached,
    retry_later, spawn_detached, sse_response,
};
use super::transact::{Pending, run_commands_detached};
use super::{AppState, ClientId, update_pending};
use crate::TonkWorkerError;
use crate::worker::{DefaultOperator, FetchLifetime, TonkState};

/// A view a page asks for.
#[derive(Debug, Deserialize)]
pub struct ViewRequest {
    /// The concept's relation, `xyz.tonk.account/name`.
    pub model: String,
    /// The view's name.
    #[serde(default)]
    pub view: Option<String>,
    /// The entity it is drawn of.
    #[serde(default)]
    pub entity: Option<String>,
    /// The relation the view is held under, where the model doesn't say it.
    #[serde(default)]
    pub relation: Option<String>,
    /// Whether the page would show why nothing is drawn of the entity.
    #[serde(default)]
    pub why: bool,
    /// The operations the page can apply (`dialog_html::wire::VERSION`).
    pub wire: u32,
}

/// What became of an event.
#[derive(Debug, Serialize)]
struct FiredResponse {
    /// Why nothing was written, where nothing was.
    #[serde(skip_serializing_if = "Option::is_none")]
    refused: Option<String>,
    /// The drawing, as it is now.
    #[serde(with = "dialog_html::wire::nonce")]
    nonce: u64,
    /// How many operations of it the page has seen what came of the event
    /// after.
    upto: usize,
    /// Whether it changed what the branch holds. A chat that shows a view
    /// says so to the person and to the agent.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    saved: bool,
}

/// A view kept for one stream. Whoever holds it sends what it says before
/// letting it go, so the stream has what was made in the order it was made.
struct Kept {
    view: View,
    frames: UnboundedSender<Bytes>,
}

impl Kept {
    fn send(&self, frame: &impl Serialize) {
        match serde_json::to_vec(frame) {
            // A page that is gone hears nothing; its stream's loop ends it.
            Ok(frame) => drop(self.frames.send(frame.into())),
            Err(error) => tonk_common::log!("a view's frame is not written: {error}"),
        }
    }

    /// What became of an event, as the page's stream now stands.
    fn answer(&self, request: &Event, refused: Option<String>, saved: bool) -> Response {
        let (nonce, upto) = self.view.stands().unwrap_or((request.nonce, request.after));
        let status = match refused {
            Some(_) => StatusCode::CONFLICT,
            None => StatusCode::OK,
        };
        let answer = FiredResponse {
            refused,
            nonce,
            upto,
            saved,
        };
        (status, Json(answer)).into_response()
    }

    /// Nothing was written: the control goes back to what the data draws.
    /// The binding of an event that waited is another's in this drawing.
    fn refuse(&mut self, request: &Event, why: String) -> Response {
        let ours = self.view.stands().map(|(nonce, _)| nonce) == Some(request.nonce);
        let ours = ours && !request.waited;
        if ours && let Some(ops) = self.view.put_back(&request.fired) {
            self.send(&Frame::Ops(ops));
        }
        self.answer(request, Some(why), false)
    }
}

/// A kept view and where it is kept: an event goes to no other branch.
#[derive(Clone)]
struct Found {
    target: QueryTarget,
    kept: Arc<tokio::sync::Mutex<Kept>>,
}

/// Do `with` the kept views, each by the drawings its page may hold.
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
fn known<T>(with: impl FnOnce(&mut HashMap<u64, Found>) -> T) -> T {
    use std::sync::LazyLock;
    static KEPT: LazyLock<Mutex<HashMap<u64, Found>>> = LazyLock::new(Default::default);
    with(&mut KEPT.lock())
}

/// Do `with` the kept views, each by the drawings its page may hold. A
/// service worker is one thread, and a branch's stack stays on it.
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
fn known<T>(with: impl FnOnce(&mut HashMap<u64, Found>) -> T) -> T {
    thread_local! {
        static KEPT: Mutex<HashMap<u64, Found>> = Mutex::default();
    }
    KEPT.with(|kept| with(&mut kept.lock()))
}

impl Found {
    /// Send `frame` of the view, locked as `kept`: its drawing is known here
    /// before the page can answer to it.
    fn send(&self, kept: &Kept, frame: &Frame) {
        if let Some((nonce, _)) = kept.view.stands() {
            known(|views| {
                views.entry(nonce).or_insert_with(|| self.clone());
            });
        }
        kept.send(frame);
    }

    /// Send the page what changed; `false` where it was not read, and the next
    /// step tries again.
    async fn step(&self, redefined: bool, env: &DefaultOperator) -> bool {
        let mut kept = self.kept.lock().await;
        match kept.view.step(redefined, env).await {
            Ok(frame) => {
                if let Some(frame) = frame {
                    self.send(&kept, &frame);
                }
                match kept.view.undrawn(env).await {
                    Ok(Some(why)) => kept.send(&why),
                    Ok(None) => {}
                    Err(error) => tonk_common::log!("why is not said: {error}"),
                }
                true
            }
            Err(error) => {
                tonk_common::log!("a view is not drawn: {error}");
                false
            }
        }
    }
}

/// How long a view is kept after its stream ended. A page that closes sends
/// what was typed in it last, and that arrives after the stream is gone.
const KEPT: Duration = Duration::from_secs(5);

/// A view that is kept. Once it is not, no event of it is taken.
struct Streamed(Found);

impl Drop for Streamed {
    fn drop(&mut self) {
        let kept = &self.0.kept;
        known(|views| views.retain(|_, found| !Arc::ptr_eq(&found.kept, kept)));
    }
}

/// Every definition of a view the branch holds, by its entity: a view that is
/// defined, changed or taken back changes the answer. Its form stays beside a
/// rule that is uninstalled, so what the rule derives is asked for too: that
/// goes with the rule, and is back when the same view is.
fn definitions() -> ConceptQuery {
    let field = |name: &str, relation: &str| {
        let relation: Relation = relation.parse().expect("a relation");
        let field = AttributeDescriptor::new(relation, "", Cardinality::Many, None);
        (name.to_owned(), field)
    };
    let fields = vec![
        field("shape", "dialog.meta/shape"),
        field("derives", "dialog.rule/derives"),
    ];
    let mut terms = Parameters::new();
    terms.insert("this".into(), Term::var("this"));
    ConceptQuery {
        terms,
        predicate: ConceptDescriptor::try_from(fields).expect("a field makes a concept"),
    }
}

/// `POST /api/repository/{repo}/branch/{branch}/view`
#[wasm_compat]
pub async fn view(
    State(state): State<AppState>,
    Path(path): Path<QueryPath>,
    client: Option<Extension<ClientId>>,
    Json(request): Json<ViewRequest>,
) -> Result<Response, TonkWorkerError> {
    if request.wire != VERSION {
        return Err(TonkWorkerError::Router(format!(
            "the page applies operations of version {}, and these are of version {VERSION}: \
             load the page again",
            request.wire
        )));
    }
    let entity = request.entity.as_deref().map(str::parse).transpose();
    let ask = Ask {
        model: request.model,
        view: request.view,
        entity: entity.map_err(|error| {
            TonkWorkerError::Router(format!("the entity does not read: {error}"))
        })?,
        relation: request.relation,
        why: request.why,
    };
    let target = QueryTarget::of(&state, path).await;
    // An answer that never ends would keep a worker that is to be replaced.
    if update_pending() || state.read().await.is_retiring() {
        return Ok(retry_later(None));
    }
    let client = client.map(|Extension(client)| client.0);
    let client = client.filter(|client| !client.is_empty());
    let (frames, stream) = unbounded_channel::<Bytes>();
    spawn_detached(async move {
        if let Err(error) = keep(&state, target, ask, client, frames).await {
            tonk_common::log!("a view is not kept any more: {error}");
        }
    });
    Ok(sse_response(UnboundedReceiverStream::new(stream)))
}

/// Keep the view `ask` asks for, sending what it says into `frames`, until the
/// page closes them or the worker takes its subscriptions away.
async fn keep(
    state: &AppState,
    target: QueryTarget,
    ask: Ask,
    client: Option<String>,
    frames: UnboundedSender<Bytes>,
) -> Result<(), TonkWorkerError> {
    // A clone, not a guard: what follows can go over the network.
    let tonk = state.read().await.clone();
    match &target {
        QueryTarget::Space { repo, .. } => {
            super::adopt::mount_on_first_use(&tonk, state, repo).await;
        }
        // It holds no view until the account's content is here.
        QueryTarget::Profile { branch } => {
            if *branch == tonk.active_branch && tonk.profile_hydration.in_progress() {
                let _ = frames.send(Bytes::from_static(PENDING_FRAME));
                let hydration = tonk.profile_hydration.clone();
                drop(tonk);
                hydration.settled().await;
            }
        }
    }
    {
        let tonk = state.read().await.clone();
        let pending = target.branch(&tonk).migration_pending(&tonk.operator).await;
        if pending.unwrap_or(false) {
            let _ = frames.send(Bytes::from_static(UPGRADING_FRAME));
        }
    }
    if let Err(error) = move_when_reached(state, &target, &frames).await {
        let failed =
            serde_json::json!({ "control": "upgrade-failed", "reason": error.to_string() });
        let _ = frames.send(Bytes::from(failed.to_string()));
    }

    if frames.is_closed() {
        return Ok(());
    }
    let tonk = state.read().await.clone();
    let env = &tonk.operator;
    let branch = target.branch(&tonk);

    // The subscription says when a view was defined. It is also what ends
    // all of it, as the worker drops a client's subscriptions once the client is
    // gone, and every one when it is replaced.
    let mut subscribe = branch.subscribe(definitions());
    if let Some(client) = client.clone() {
        subscribe = subscribe.client(client);
    }
    let mut defined = match subscribe.perform(env).await {
        Ok(defined) => defined,
        Err(error) if is_absence(&error) => {
            let pending = Bytes::from_static(PENDING_FRAME);
            let _ = frames.send(pending.clone());
            let waiting = tonk.reactor.register_pending(
                branch.repository.name(),
                branch.name,
                definitions(),
                client,
                0,
                pending,
            );
            let mut waiting = waiting.map_err(|error| failed(&error))?;
            // Its own notice, then the first answer of the branch.
            waiting.recv().await;
            let here = {
                let first = std::pin::pin!(waiting.recv());
                let gone = std::pin::pin!(frames.closed());
                matches!(select(first, gone).await, Either::Left((Some(_), _)))
            };
            if !here {
                return Ok(());
            }
            waiting
        }
        Err(error) => return Err(failed(&error)),
    };
    let session = branch.acquire(env).await.map_err(|error| failed(&error))?;

    let view = View::new(session.state.stack().clone(), ask);
    let kept = Kept {
        view,
        frames: frames.clone(),
    };
    let found = Found {
        target,
        kept: Arc::new(tokio::sync::Mutex::new(kept)),
    };
    let streamed = Streamed(found.clone());
    let mut delivered = session.state.delivered();
    let mut redefined = false;
    loop {
        // Before the step: what lands during it wakes the loop again.
        delivered.borrow_and_update();
        if found.step(redefined, env).await {
            redefined = false;
        }
        let gone = std::pin::pin!(frames.closed());
        let told = std::pin::pin!(defined.recv());
        let moved = std::pin::pin!(delivered.changed());
        match select(gone, select(told, moved)).await {
            Either::Right((Either::Left((Some(_), _)), _)) => redefined = true,
            Either::Right((Either::Right((Ok(()), _)), _)) => {}
            _ => break,
        }
    }
    // The stream ends here for a page that still reads it.
    found.kept.lock().await.frames = unbounded_channel().0;
    drop(frames);
    if !state.read().await.is_retiring() {
        // It follows the branch still: an event is refused where what it sends
        // changed.
        let mut over = std::pin::pin!(crate::sleep(KEPT));
        loop {
            delivered.borrow_and_update();
            found.step(false, env).await;
            let moved = std::pin::pin!(delivered.changed());
            match select(over.as_mut(), moved).await {
                Either::Right((Ok(()), _)) => {}
                _ => break,
            }
        }
    }
    drop(streamed);
    Ok(())
}

/// `POST /api/repository/{repo}/branch/{branch}/view/fired`
#[wasm_compat]
pub async fn fired(
    State(state): State<AppState>,
    Path(path): Path<QueryPath>,
    client: Option<Extension<ClientId>>,
    lifetime: Option<Extension<FetchLifetime>>,
    Json(request): Json<Event>,
) -> Result<Response, TonkWorkerError> {
    let target = QueryTarget::of(&state, path).await;
    let client = client.map(|Extension(client)| client);
    if let (QueryTarget::Profile { .. }, Some(client)) = (&target, &client) {
        super::transact::refuse_sealed(&state, client).await?;
    }
    let found = known(|views| views.get(&request.nonce).cloned());
    let Some(found) = found.filter(|found| found.target == target) else {
        return Err(TonkWorkerError::NotFound(
            "the view is not kept here any more".into(),
        ));
    };
    let tonk = state.read().await.clone();
    let (answer, effect) = {
        let mut kept = found.kept.lock().await;
        post(&tonk, &found, &mut kept, &request, client.as_ref()).await?
    };
    if let Some(effect) = effect {
        let (repo, branch) = match target {
            QueryTarget::Space { repo, branch } => (repo, branch),
            QueryTarget::Profile { branch } => (String::new(), branch),
        };
        let origin = super::CommandOrigin {
            repo,
            branch,
            client,
        };
        let landed = Some(Pending::Landed(effect));
        run_commands_detached(state, origin, landed, lifetime).await;
    }
    Ok(answer)
}

/// The drawing a page asks the rows of.
#[derive(Debug, Deserialize)]
pub struct RowsRequest {
    /// The drawing the page holds.
    #[serde(with = "dialog_html::wire::nonce")]
    pub nonce: u64,
}

/// Which entity each row of a drawing is of.
#[derive(Debug, Serialize)]
struct RowsResponse {
    /// The drawing, as it is now.
    #[serde(with = "dialog_html::wire::nonce")]
    nonce: u64,
    /// How many operations of it the page has these nodes after.
    upto: usize,
    rows: Vec<DrawnRow>,
}

/// `POST /api/repository/{repo}/branch/{branch}/view/rows`
#[wasm_compat]
pub async fn rows(
    State(state): State<AppState>,
    Path(path): Path<QueryPath>,
    Json(request): Json<RowsRequest>,
) -> Result<Response, TonkWorkerError> {
    let target = QueryTarget::of(&state, path).await;
    let found = known(|views| views.get(&request.nonce).cloned());
    let found = found.filter(|found| found.target == target);
    let gone = || TonkWorkerError::NotFound("the view is not kept here any more".into());
    let found = found.ok_or_else(gone)?;
    let kept = found.kept.lock().await;
    let (nonce, upto) = kept.view.stands().ok_or_else(gone)?;
    let rows = kept.view.rows();
    Ok(Json(RowsResponse { nonce, upto, rows }).into_response())
}

/// Write the command that `request` fires, and send the page of `kept` what
/// came of it; with what performs the command, where a provider does.
async fn post(
    tonk: &TonkState,
    found: &Found,
    kept: &mut Kept,
    request: &Event,
    client: Option<&ClientId>,
) -> Result<(Response, Option<Effect>), TonkWorkerError> {
    let env = &tonk.operator;
    let (fired, command) = match kept.view.command(request) {
        Ok(sent) => sent,
        Err(why) => return Ok((kept.refuse(request, why), None)),
    };
    let session = found.target.branch(tonk).acquire(env).await;
    let session = session.map_err(|error| failed(&error))?;
    let stack = session.state.stack();
    let mut tick = Changes::new();
    if let Some(client) = client {
        super::command::client_row(&mut tick, client);
    }
    let (before, landed) = {
        // In turn with the branch's other writers.
        let _committing = session.transactor().lock().await;
        let before = session.handle().revision();
        let landed = match Document::send(stack, command, env).await {
            Ok(document) => document.commit(stack, tick, |_, _| false, env).await,
            Err(refused) => Err(refused),
        };
        (before, landed)
    };
    let landed = match landed {
        Ok(landed) => landed,
        Err(error) => return Ok((kept.refuse(request, error.to_string()), None)),
    };
    session.poll(env).await;
    // The command is written: nothing after it is a refusal.
    match kept.view.landed(&fired, env).await {
        Ok(Some(frame)) => found.send(kept, &frame),
        Ok(None) => {}
        Err(error) => tonk_common::log!("a view is not drawn after its event: {error}"),
    }
    let after = Some(landed.revision);
    let trees = [&before, &after].map(|at| at.as_ref().map(|at| at.tree.clone()));
    let saved = trees[0] != trees[1];
    if let (QueryTarget::Space { repo, .. }, true) = (&found.target, saved) {
        tonk.sync_queue.mark_dirty(repo, super::sync::now_millis());
    }
    let (QueryTarget::Space { branch, .. } | QueryTarget::Profile { branch }) = &found.target;
    super::transact::announce_local_commit(branch, &before, &after);
    Ok((kept.answer(request, None, saved), landed.effect))
}

fn failed(error: &dyn std::fmt::Display) -> TonkWorkerError {
    TonkWorkerError::Internal(error.to_string())
}

// Native because the fixture is. The route is the same in the service worker,
// and what a view says is tested on both in `tonk-document`.
#[cfg(all(test, not(all(target_arch = "wasm32", target_os = "unknown"))))]
mod tests {
    use ::axum::Router;
    use ::axum::body::Body;
    use ::axum::http::Request;
    use http_body_util::BodyExt as _;
    use serde_json::{Value, json};
    use tonk_schema::prelude::DidExt as _;
    use tower::ServiceExt as _;

    use super::*;
    use crate::router::ViewBinding;
    use crate::router::command::tests::native::test_state;
    use crate::router::library::SPACE;
    use crate::router::repository::{
        BranchConfiguration, RepositoryConfiguration, create_repository,
    };

    const TODO: &str = r#"(concept :todo/title :the app.todo/title :as text)
(concept :todo/rename :the app.todo/rename :as {:todo entity :title text})
(rule (_ :todo/rename! {:todo ?todo :title ?title}) (assert (?todo :todo/title ?title)))
(assert (todo:1 :todo/title "Milk"))"#;

    const CARD: &str = r#"(concept :todo-view/ui :the app.todo.title.view/ui :as {:html any})
(view/html (?this :todo-view/ui ?view)
  (?this :todo/title ?title)
  (?view = [:input {:value ?title
                    :oninput (:todo/rename! {:todo ?this :title .target.value})}]))"#;

    /// The frames of a view's stream.
    struct Page {
        body: Body,
        held: Vec<u8>,
    }

    impl Page {
        /// The next frame; `None` once the stream ended.
        async fn next(&mut self) -> Option<Value> {
            let mut frame = async || loop {
                if let Some(end) = self.held.windows(2).position(|two| two == b"\n\n") {
                    let event: Vec<u8> = self.held.drain(..end + 2).collect();
                    let text = std::str::from_utf8(&event[..end]).expect("text");
                    let data = text.strip_prefix("data: ").expect("an event");
                    return Some(serde_json::from_str(data).expect("JSON"));
                }
                let more = self.body.frame().await?.expect("the stream is read");
                self.held.extend(more.into_data().expect("data"));
            };
            let limit = Duration::from_secs(30);
            tokio::time::timeout(limit, frame()).await.expect("in time")
        }

        /// The next frame that is not a notice.
        async fn drawn(&mut self) -> Value {
            loop {
                let frame = self.next().await.expect("the stream goes on");
                if frame.get("control").is_none() {
                    return frame;
                }
            }
        }
    }

    struct Host {
        state: AppState,
        app: Router,
        at: String,
    }

    impl Host {
        /// A worker with a space that says `text`.
        async fn holding(text: &str) -> Host {
            let state = test_state().await;
            let main = BranchConfiguration::default();
            let branches = RepositoryConfiguration::default().branch("main", main);
            let made = {
                let tonk = state.read().await;
                create_repository(&tonk, "Todos", &branches).await
            };
            let repo = made.expect("the space is made").did().repo_key().to_owned();
            let (app, _) = crate::api_router_from_state(state.clone());
            let at = format!("/api/repository/{repo}/branch/main");
            let host = Host { state, app, at };
            host.write(text).await;
            host
        }

        async fn post(&self, at: &str, body: impl Into<Body>, client: Option<&str>) -> Response {
            let mut request = Request::post(at)
                .header("content-type", "application/json")
                .body(body.into())
                .expect("a request");
            if let Some(client) = client {
                request.extensions_mut().insert(ClientId(client.into()));
            }
            self.app.clone().oneshot(request).await.expect("an answer")
        }

        async fn write(&self, text: &str) {
            let at = format!("{}/evaluate", self.at);
            let answer = self.post(&at, text.to_owned(), None).await;
            let status = answer.status();
            let said = answer.into_body().collect().await.expect("a body");
            assert_eq!(status, StatusCode::OK, "{:?}", said.to_bytes());
        }

        /// The rows `text` asks for.
        async fn rows(&self, text: &str) -> Vec<String> {
            let at = format!("{}/evaluate", self.at);
            let answer = self.post(&at, text.to_owned(), None).await;
            let answer = json(answer).await;
            let rows = answer["matches_after"][0]["results"].as_array();
            let rows = rows.expect("rows").iter();
            rows.map(|row| row["text"].as_str().expect("a row").to_owned())
                .collect()
        }

        async fn view(&self, entity: &str) -> Page {
            let ask = json!({
                "model": "app.todo/title", "view": "ui", "entity": entity, "why": true,
                "wire": VERSION,
            });
            let at = format!("{}/view", self.at);
            let answer = self.post(&at, ask.to_string(), None).await;
            assert_eq!(answer.status(), StatusCode::OK);
            Page {
                body: answer.into_body(),
                held: Vec::new(),
            }
        }

        /// Type `text` into the field of the view `drawn` says, as a page
        /// that applied `after` operations.
        async fn typed(&self, drawn: &Value, after: usize, text: &str) -> Response {
            let event = json!({
                "nonce": drawn["nonce"],
                "after": after,
                "fired": { "binding": binding(drawn), "data": [{ "Text": text }] },
            });
            let at = format!("{}/view/fired", self.at);
            self.post(&at, event.to_string(), None).await
        }
    }

    async fn json(answer: Response) -> Value {
        let body = answer.into_body().collect().await.expect("a body");
        serde_json::from_slice(&body.to_bytes()).expect("JSON")
    }

    /// The elements `frame` creates or sets.
    fn elements(frame: &Value) -> impl Iterator<Item = &Value> {
        let ops = frame["ops"].as_array().into_iter().flatten();
        let nodes = ops.filter_map(|op| op.get("Create").or(op.get("Set")));
        nodes.filter_map(|op| op["node"].get("Element"))
    }

    /// What the field of `frame` holds.
    fn value(frame: &Value) -> Option<&str> {
        let attributes = elements(frame).next()?["attributes"].as_array()?;
        attributes.iter().find(|of| of[0] == "value")?[1].as_str()
    }

    fn binding(frame: &Value) -> &Value {
        &elements(frame).next().expect("a field")["events"][0]["binding"]
    }

    fn count(frame: &Value) -> usize {
        frame["ops"].as_array().expect("operations").len()
    }

    #[dialog_common::test]
    async fn it_streams_a_view_and_each_change_of_it() {
        let host = Host::holding(&format!("{TODO}\n{CARD}")).await;
        let mut page = host.view("todo:1").await;
        let drawn = page.drawn().await;
        assert_eq!(drawn["from"], 0);
        assert_eq!(drawn["ops"][0]["Begin"]["version"], VERSION);
        assert_eq!(value(&drawn), Some("Milk"));

        host.write(r#"(assert (todo:1 :todo/title "Oats"))"#).await;
        let changed = page.drawn().await;
        assert_eq!(changed["nonce"], drawn["nonce"]);
        assert_eq!(changed["from"], count(&drawn));
        assert_eq!(value(&changed), Some("Oats"));
    }

    #[dialog_common::test]
    async fn it_writes_what_an_event_sends_and_says_how_far_the_page_has_to_be() {
        let host = Host::holding(&format!("{TODO}\n{CARD}")).await;
        let mut page = host.view("todo:1").await;
        let drawn = page.drawn().await;

        let answer = host.typed(&drawn, count(&drawn), "Oats").await;
        assert_eq!(answer.status(), StatusCode::OK);
        let answer = json(answer).await;
        assert_eq!(answer["nonce"], drawn["nonce"]);
        assert_eq!(answer["saved"], true);

        let changed = page.drawn().await;
        assert_eq!(value(&changed), Some("Oats"));
        assert_eq!(answer["upto"], count(&drawn) + count(&changed));
        let asked = host.rows("(select (todo:1 :todo/title ?title))").await;
        assert_eq!(asked, [r#"(todo:1 :todo/title "Oats")"#]);
    }

    /// A space an earlier release laid out is left as it is, says so on its
    /// page and to who writes, each time, and is drawn once its person asked
    /// for it. Nobody else may ask: a page of the space, by whichever program its
    /// requests are relayed, is refused.
    #[dialog_common::test]
    async fn it_draws_a_space_of_an_earlier_release_once_its_person_asks() {
        let _trial = dialog_reactor::trial::helpers::as_of(dialog_reactor::trial::Build::Trial);
        let host = Host::holding(&format!("{TODO}\n{CARD}")).await;
        let repo = host.at.split('/').nth(3).expect("a repository").to_owned();
        let stands = async || {
            let tonk = host.state.read().await.clone();
            let main = tonk.reactor.repository(&repo).branch("main");
            let session = main.acquire(&tonk.operator).await.unwrap();
            let branch = session.handle();
            let earlier = branch.needs_migration(&tonk.operator).await.unwrap();
            (earlier, branch.revision())
        };
        {
            let tonk = host.state.read().await.clone();
            let main = tonk.reactor.repository(&repo).branch("main");
            let session = main.acquire(&tonk.operator).await.unwrap();
            let disowned = tonk_migration::helpers::disown(session.handle(), &tonk.operator).await;
            disowned.expect("nothing says that it is of this release");
            let earlier = session.handle().rekey_storage(0);
            earlier.perform(&tonk.operator).await.expect("laid out");
        }
        let before = stands().await;
        assert!(before.0);

        let mut page = host.view("todo:1").await;
        assert_eq!(page.next().await.unwrap()["control"], "upgrading");
        assert_eq!(page.next().await.unwrap()["control"], "earlier-release");
        for _ in 0..2 {
            let write = r#"(assert (todo:1 :todo/title "Oats"))"#;
            let at = format!("{}/evaluate", host.at);
            let answer = host.post(&at, write, None).await;
            assert_eq!(answer.status(), StatusCode::CONFLICT);
            let said = json(answer).await;
            assert_eq!(said["error"]["code"], "EARLIER_RELEASE", "{said}");
        }

        let at = format!("{}/move/convert", host.at);
        for client in [
            None,
            Some("guest"),
            Some("agent-peer-view-1"),
            Some("mcp-1"),
        ] {
            let answer = host.post(&at, "", client).await;
            assert_eq!(answer.status(), StatusCode::FORBIDDEN);
        }
        assert_eq!(stands().await, before, "nothing was changed");

        let mut request = Request::post(&at).body(Body::empty()).unwrap();
        request.extensions_mut().insert(crate::router::OwnPage);
        let answer = host.app.clone().oneshot(request).await.unwrap();
        assert_eq!(answer.status(), StatusCode::NO_CONTENT);
        assert_eq!(value(&page.drawn().await), Some("Milk"));
        assert!(!stands().await.0);
    }

    /// Nothing is written of a page that showed something else, and its field
    /// goes back to what is there.
    #[dialog_common::test]
    async fn it_refuses_an_event_of_a_page_that_is_behind() {
        let host = Host::holding(&format!("{TODO}\n{CARD}")).await;
        let mut page = host.view("todo:1").await;
        let drawn = page.drawn().await;

        let answer = host.typed(&drawn, count(&drawn) - 1, "Oats").await;
        assert_eq!(answer.status(), StatusCode::CONFLICT);
        let answer = json(answer).await;
        assert!(answer["refused"].is_string(), "{answer}");
        let back = page.drawn().await;
        assert_eq!(value(&back), Some("Milk"));
        assert_eq!(answer["upto"], count(&drawn) + count(&back));
        let asked = host.rows("(select (todo:1 :todo/title ?title))").await;
        assert_eq!(asked, [r#"(todo:1 :todo/title "Milk")"#]);
    }

    /// The worker was stopped with an edit waiting: the next one, which draws
    /// the view again, writes it as what it posts. One of a record that is
    /// gone is refused, and no field that is there is set for it.
    #[dialog_common::test]
    async fn it_writes_an_edit_that_waited_while_it_was_away() {
        let host = Host::holding(&format!("{TODO}\n{CARD}")).await;
        let mut page = host.view("todo:1").await;
        let before = page.drawn().await;
        let event = &elements(&before).next().expect("a field")["events"][0];
        let fired = json!({ "binding": event["binding"], "data": [{ "Text": "Oats" }],
                            "command": event["command"] });
        drop(page);

        let send = async |drawn: &Value| {
            let event = json!({ "nonce": drawn["nonce"], "after": count(drawn),
                                "fired": fired, "waited": true });
            host.post(&format!("{}/view/fired", host.at), event.to_string(), None)
                .await
        };
        host.write(r#"(assert (todo:2 :todo/title "Tea"))"#).await;
        let mut other = host.view("todo:2").await;
        let drawn = other.drawn().await;
        let answer = send(&drawn).await;
        assert_eq!(answer.status(), StatusCode::CONFLICT);
        assert_eq!(json(answer).await["upto"], count(&drawn), "nothing is set");

        let mut page = host.view("todo:1").await;
        let drawn = page.drawn().await;
        assert_ne!(drawn["nonce"], before["nonce"]);
        assert_eq!(send(&drawn).await.status(), StatusCode::OK);
        assert_eq!(value(&page.drawn().await), Some("Oats"));
        let asked = host.rows("(select (?todo :todo/title ?title))").await;
        assert_eq!(
            asked,
            [
                r#"(todo:1 :todo/title "Oats")"#,
                r#"(todo:2 :todo/title "Tea")"#
            ]
        );
    }

    /// The view arrives while the page waits, as one that syncs in does.
    #[dialog_common::test]
    async fn it_draws_a_view_that_arrives_later() {
        let host = Host::holding(TODO).await;
        let mut page = host.view("todo:1").await;
        assert_eq!(page.drawn().await["absent"], "view");
        host.write(CARD).await;
        assert_eq!(value(&page.drawn().await), Some("Milk"));
    }

    /// The form of a view stays when the view is uninstalled, so neither that
    /// nor the same view put back is seen by the form alone.
    #[dialog_common::test]
    async fn it_follows_a_view_that_is_uninstalled_and_put_back() {
        let host = Host::holding(&format!("{TODO}\n{CARD}")).await;
        let mut page = host.view("todo:1").await;
        assert_eq!(value(&page.drawn().await), Some("Milk"));

        host.write("(concept :rule/derives :the dialog.rule/derives :as entity)")
            .await;
        let rules = "(select (?rule :rule/derives on:app.todo.title.view/ui))";
        let rules = host.rows(rules).await;
        let [rule] = &rules[..] else {
            panic!("one rule draws it: {rules:?}");
        };
        let rule = rule.trim_start_matches('(').split(' ').next();
        host.write(&format!("(uninstall {})", rule.expect("an entity")))
            .await;
        assert_eq!(page.drawn().await["absent"], "view");

        host.write(CARD).await;
        assert_eq!(value(&page.drawn().await), Some("Milk"));
    }

    #[dialog_common::test]
    async fn it_answers_no_event_of_a_view_that_is_gone() {
        let host = Host::holding(&format!("{TODO}\n{CARD}")).await;
        let mut page = host.view("todo:1").await;
        let drawn = page.drawn().await;
        let elsewhere = Host {
            state: host.state.clone(),
            app: host.app.clone(),
            at: host.at.replace("/main", "/other"),
        };
        let answer = elsewhere.typed(&drawn, count(&drawn), "Oats").await;
        assert_eq!(answer.status(), StatusCode::NOT_FOUND);

        drop(page);
        let limit = Duration::from_secs(30);
        let closed = async {
            while host.typed(&drawn, 0, "Oats").await.status() != StatusCode::NOT_FOUND {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        };
        tokio::time::timeout(limit, closed).await.expect("in time");
        let asked = host.rows("(select (todo:1 :todo/title ?title))").await;
        assert_eq!(asked, [r#"(todo:1 :todo/title "Milk")"#]);
    }

    /// What was typed last arrives once the page that sent it is closed.
    #[dialog_common::test]
    async fn it_takes_an_event_that_arrives_after_its_stream_closed() {
        let host = Host::holding(&format!("{TODO}\n{CARD}")).await;
        let mut page = host.view("todo:1").await;
        let drawn = page.drawn().await;
        drop(page);
        tokio::time::sleep(Duration::from_millis(500)).await;
        let answer = host.typed(&drawn, count(&drawn), "Oats").await;
        assert_eq!(answer.status(), StatusCode::OK);
        let asked = host.rows("(select (todo:1 :todo/title ?title))").await;
        assert_eq!(asked, [r#"(todo:1 :todo/title "Oats")"#]);
    }

    #[dialog_common::test]
    async fn it_says_why_nothing_is_drawn_and_what_is_there_without_a_view() {
        let host = Host::holding(TODO).await;
        let mut page = host.view("todo:1").await;
        let milk = json!({ "text": r#"(todo:1 :todo/title "Milk")"#, "lacks": [] });
        let absent = json!({ "absent": "view", "facts": milk });
        assert_eq!(page.drawn().await, absent);

        host.write(CARD).await;
        let mut page = host.view("todo:2").await;
        assert_eq!(count(&page.drawn().await), 1, "nothing but the beginning");
        let why = "nothing says `:todo/title` of it";
        let lacks = json!([{ "line": 0, "why": why }]);
        let undrawn = json!({ "text": "(todo:2 :todo/title _)", "lacks": lacks });
        assert_eq!(page.drawn().await, json!({ "undrawn": undrawn }));

        host.write(r#"(assert (todo:2 :todo/title "Oats"))"#).await;
        assert_eq!(value(&page.drawn().await), Some("Oats"));
    }

    #[dialog_common::test]
    async fn it_says_which_entity_a_row_is_of() {
        let host = Host::holding(&format!("{TODO}\n{CARD}")).await;
        let mut page = host.view("todo:1").await;
        let drawn = page.drawn().await;
        let at = format!("{}/view/rows", host.at);
        let ask = json!({ "nonce": drawn["nonce"] }).to_string();
        let answer = json(host.post(&at, ask, None).await).await;
        let row = json!({ "node": 0, "entity": "todo:1", "relation": "app.todo/title" });
        let expected = json!({
            "nonce": drawn["nonce"], "upto": count(&drawn), "rows": [row],
        });
        assert_eq!(answer, expected);
        let other = json!({ "nonce": "1" }).to_string();
        let answer = host.post(&at, other, None).await;
        assert_eq!(answer.status(), StatusCode::NOT_FOUND);
    }

    /// A stream left open would keep this worker once another replaces it.
    #[dialog_common::test]
    async fn it_ends_the_stream_when_the_worker_is_replaced() {
        let host = Host::holding(&format!("{TODO}\n{CARD}")).await;
        let mut page = host.view("todo:1").await;
        page.drawn().await;
        host.state.read().await.reactor.shutdown();
        assert_eq!(page.next().await, None);
    }

    #[dialog_common::test]
    async fn it_refuses_a_page_that_applies_other_operations() {
        let host = Host::holding(TODO).await;
        let ask = json!({ "model": "app.todo/title", "wire": VERSION + 1 });
        let at = format!("{}/view", host.at);
        let answer = host.post(&at, ask.to_string(), None).await;
        assert_eq!(answer.status(), StatusCode::BAD_REQUEST);
    }

    /// A page shown inside another is bound to its space, and writes the
    /// profile no more through a view than through `/transact`.
    #[dialog_common::test]
    async fn it_takes_no_event_for_the_profile_from_a_sealed_guest() {
        let host = Host::holding(TODO).await;
        let (at, bindings) = {
            let tonk = host.state.read().await;
            let branch = &tonk.active_branch;
            let at = format!("/api/repository/profile:tonk/branch/{branch}/view/fired");
            (at, tonk.view_bindings.clone())
        };
        let binding = ViewBinding {
            repo: "some-repo".to_owned(),
            branch: "main".to_owned(),
        };
        let guest = ClientId("guest".into());
        bindings.write().await.insert(guest, binding);
        let event = json!({ "nonce": "1", "after": 0, "fired": { "binding": 0, "data": [] } });
        let answer = host.post(&at, event.to_string(), Some("guest")).await;
        assert_eq!(answer.status(), StatusCode::FORBIDDEN);
        let answer = host.post(&at, event.to_string(), Some("page")).await;
        assert_eq!(answer.status(), StatusCode::NOT_FOUND, "it is let in");
    }

    /// A page written as one form, opened by its path as a tab opens it: what
    /// the tab's session says of it is what the page is drawn by.
    #[dialog_common::test]
    async fn it_draws_a_page_that_is_its_own_view() {
        let page = r#"(concept :tonk/load :the xyz.tonk/load :as {:path text})
(concept :page/path :the router.dialog/path :as any)
(concept :route/at :the router.dialog/at :as any)
(concept :route/path :the router.dialog/route :as any)
(rule (deduce (?tab :route/path ?path)) (?tab :route/at ?path :in :session))
(concept :site/concept :the xyz.tonk.site/concept :as entity)
(concept :site/drawn :the xyz.tonk.site/drawn :as text)
(assert (:notes/index :page/path* '[:notes]))
(view/html (?tab :notes/index ?view)
  (?tab :route/path [:notes])
  (?todo :todo/title ?title)
  (?view = [:main [:h1 "Notes"] [:ul ... (distinct [:li ?title])]]))"#;
        let host = Host::holding(&format!("{TODO}\n{page}")).await;
        let load = json!({ "invoke": { "command": ":tonk/load", "this": "site:1",
                                       "record": { "path": "/notes" } } });
        let at = format!("{}/transact", host.at);
        let answer = host.post(&at, load.to_string(), None).await;
        assert_eq!(answer.status(), StatusCode::OK);
        let said = async |name: &str| {
            let rows = host
                .rows(&format!("(select (site:1 :site/{name} ?is :in :session))"))
                .await;
            let [row] = &rows[..] else {
                panic!("the tab is stamped once: {rows:?}");
            };
            let is = row.split(' ').nth(2).expect("a value");
            is.trim_matches(['"', ')', ':']).to_owned()
        };
        let mut ask = json!({ "model": said("concept").await, "view": "ui",
                              "entity": "site:1", "relation": said("drawn").await,
                              "wire": VERSION });
        let first = async |ask: &Value| {
            let at = format!("{}/view", host.at);
            let answer = host.post(&at, ask.to_string(), None);
            let mut page = Page {
                body: answer.await.into_body(),
                held: Vec::new(),
            };
            page.drawn().await
        };
        let drawn = first(&ask).await;
        assert!(drawn.to_string().contains("Milk"), "{ask}: {drawn}");
        ask["relation"] = json!("concept.notes/none");
        assert_eq!(first(&ask).await["absent"], "view");
    }

    /// The guides that show how a view is written.
    const GUIDES: [(&str, &str); 9] = [
        (
            "views",
            include_str!("../../../tonk-cli/src/guide-views.md"),
        ),
        (
            "routes",
            include_str!("../../../tonk-cli/src/guide-routes.md"),
        ),
        (
            "events",
            include_str!("../../../tonk-cli/src/guide-events.md"),
        ),
        (
            "notation",
            include_str!("../../../tonk-cli/src/guide-notation.md"),
        ),
        (
            "tutorial",
            include_str!("../../../tonk-cli/src/guide-tutorial.md"),
        ),
        (
            "tonk-code",
            include_str!("../../../tonk-cli/src/guide-element-tonk-code.md"),
        ),
        (
            "tonk-display",
            include_str!("../../../tonk-cli/src/guide-element-tonk-display.md"),
        ),
        (
            "tonk-prose",
            include_str!("../../../tonk-cli/src/guide-element-tonk-prose.md"),
        ),
        (
            "tonk-table",
            include_str!("../../../tonk-cli/src/guide-element-tonk-table.md"),
        ),
    ];

    /// The examples of a guide that write a view, those that show a mistake
    /// left out.
    fn views(guide: &str) -> Vec<&str> {
        let blocks = guide.split("```clj\n").skip(1);
        let blocks = blocks.map(|block| block.split("```").next().expect("a block"));
        blocks
            .filter(|block| block.contains("(view/html ("))
            .collect()
    }

    impl Host {
        /// The first thing a page is told that shows `model`, by its view
        /// `view`, of `entity`.
        async fn page(&self, model: &str, view: &str, entity: Option<&str>) -> Value {
            let ask = json!({
                "model": model, "view": view, "entity": entity, "why": true, "wire": VERSION,
            });
            self.told(ask).await
        }

        /// The first thing a page is told that asks for `ask`.
        async fn told(&self, ask: Value) -> Value {
            let at = format!("{}/view", self.at);
            let answer = self.post(&at, ask.to_string(), Some("page")).await;
            assert_eq!(answer.status(), StatusCode::OK);
            let (body, held) = (answer.into_body(), Vec::new());
            Page { body, held }.drawn().await
        }

        /// What a tab shows that opens `path`: the page of the path it
        /// matches, of the tab's site.
        async fn open(&self, path: &str) -> Value {
            let at = format!("{}/site", self.at);
            let answer = self
                .post(&at, json!({ "path": path }).to_string(), Some("page"))
                .await;
            assert_eq!(answer.status(), StatusCode::OK);
            let site = json(answer).await["site"].as_str().unwrap().to_owned();
            self.write(
                "(concept :tab/shows :the xyz.tonk.site/concept :as entity)
                 (concept :tab/drawn :the xyz.tonk.site/drawn :as text)",
            )
            .await;
            let asked = format!("(select ({site} :tab/shows ?model :in :session))");
            let row = self.rows(&asked).await.pop().expect("a path matches");
            let model = row.split(" :tab/shows :").nth(1).expect("a model");
            let model = model.split([' ', ')']).next().unwrap();
            let asked = format!("(select ({site} :tab/drawn ?drawn :in :session))");
            let row = self.rows(&asked).await.pop().expect("a relation");
            let drawn = row.split('"').nth(1).expect("a relation");
            self.told(json!({
                "model": model, "relation": drawn, "entity": site, "why": true, "wire": VERSION,
            }))
            .await
        }
    }

    /// Whoever types an example that writes a view sees it on a page: each of
    /// them is stored where a page looks for the view of a concept (#2689), or
    /// has a path, or is read by another view of the example.
    #[dialog_common::test]
    async fn it_finds_every_view_the_guides_show() {
        let mut shown = 0;
        for (topic, guide) in GUIDES {
            for example in views(guide) {
                let host = Host::holding(example).await;
                for view in example.split("(view/html (").skip(1) {
                    shown += 1;
                    let name = view.split_whitespace().nth(1).expect("a relation");
                    let page = example.contains(&format!("(assert ({name} :page/path* "));
                    if page || example.contains(&format!(" {name} {{:html ")) {
                        continue;
                    }
                    let declared = format!("(concept {name} :the ");
                    let the = example.split(&declared).nth(1);
                    let the = the.unwrap_or_else(|| panic!("{topic}: nothing declares {name}"));
                    let the = the.split_whitespace().next().unwrap();
                    let (model, facet) = the
                        .split_once(".view/")
                        .unwrap_or_else(|| panic!("{topic}: no page looks for {name} under {the}"));
                    let (domain, last) = model.rsplit_once('.').expect("a domain");
                    let model = format!("{domain}/{last}");
                    let entity = (facet != "directory").then_some("some:thing");
                    let told = host.page(&model, facet, entity).await;
                    assert!(told.get("absent").is_none(), "{topic} {name}: {told}");
                    assert!(told.get("refused").is_none(), "{topic} {name}: {told}");
                }
            }
        }
        assert!(shown > 15, "only {shown} views were found in the guides");
    }

    /// The examples of the guides, typed as they are written, are drawn at the
    /// addresses the guides give.
    #[dialog_common::test]
    async fn it_draws_the_guides_examples_at_their_address() {
        let guide = |topic: &str| views(GUIDES.iter().find(|of| of.0 == topic).unwrap().1);
        let routes = guide("routes");
        // What path a tab is at is a rule of the library.
        let library = crate::router::library::document(SPACE).await.unwrap();
        let host = Host::holding(&library).await;
        host.write(routes[0]).await;
        host.write(routes[1]).await;
        let index = host.open("/notes").await.to_string();
        assert!(index.contains("First note"), "{index}");
        let link = index.split(r#"["href",""#).nth(1).expect("a link");
        let note = host.open(link.split('"').next().unwrap()).await;
        let note = note.to_string();
        assert!(note.contains("First note"), "{note}");
        assert!(note.contains("All notes"), "{note}");

        let host = Host::holding(guide("views")[0]).await;
        host.write(r#"(assert (task:one :task/title "Milk"))"#)
            .await;
        let line = host.page("demo.task/title", "ui", Some("task:one")).await;
        assert!(line.to_string().contains("Milk"), "{line}");

        let host = Host::holding(guide("events")[0]).await;
        let button = host.page("demo.counter/count", "ui", Some("counter:desk"));
        let button = button.await.to_string();
        assert!(button.contains("\"button\""), "{button}");
    }
}
