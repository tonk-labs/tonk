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
//! `POST .../view/fired` sends an event back ([`FiredRequest`]). What it
//! changed goes on the stream alone, so that the page applies everything in
//! one order; the answer says how far the page has to be to have seen it.
//!
//! A browser stops a worker that is idle, and what it kept is gone. The next
//! one draws the view of such an event for the event alone ([`away`]), so that
//! it does not matter whether its page is still there. One that is not taken,
//! and that no page is left to hear of, is said to the next page that shows
//! the same ([`Notice`]).

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;

use ::axum::Json;
use ::axum::body::Bytes;
use ::axum::extract::{Extension, Path, State};
use ::axum::http::StatusCode;
use ::axum::response::{IntoResponse, Response};
use dialog_corpus::{Changes, Entity, Selector, Value};
use dialog_html::wire::VERSION;
use dialog_html::{Datum, Fired};
use dialog_notation::Syntax;
use dialog_query::{
    AttributeDescriptor, Cardinality, ConceptDescriptor, ConceptQuery, Parameters, Relation, Term,
};
use dialog_repository::{Effect, Stack, session_layer};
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
#[derive(Debug, Clone, Deserialize)]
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

impl ViewRequest {
    /// It, as a view is kept for it.
    fn ask(self) -> Result<Ask, TonkWorkerError> {
        if self.wire != VERSION {
            return Err(TonkWorkerError::Router(format!(
                "the page applies operations of version {}, and these are of version {VERSION}: \
                 load the page again",
                self.wire
            )));
        }
        let entity = self.entity.as_deref().map(str::parse).transpose();
        Ok(Ask {
            model: self.model,
            view: self.view,
            entity: entity.map_err(|error| {
                TonkWorkerError::Router(format!("the entity does not read: {error}"))
            })?,
            relation: self.relation,
            why: self.why,
        })
    }
}

/// An event of a view, and what draws the view again where it is not kept: a
/// browser stops a worker that is idle, and the tab may be gone before the
/// next one could draw it anything.
#[derive(Debug, Clone, Deserialize)]
pub struct FiredRequest {
    #[serde(flatten)]
    event: Event,
    /// What no other event has. One that comes twice is taken once.
    #[serde(default)]
    id: Option<String>,
    /// What the page asked for the view with.
    #[serde(default)]
    asked: Option<ViewRequest>,
    /// Where the tab was, where the view is of the branch the tab shows.
    #[serde(default)]
    tab: Option<Tab>,
}

/// A tab, and the path it has open on the branch it shows.
#[derive(Debug, Clone, Deserialize)]
struct Tab {
    site: String,
    path: String,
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
    /// The view was drawn for the event alone: the page has to ask for it
    /// anew, and the drawing it holds takes no other.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    gone: bool,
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
            gone: false,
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
    ask: Ask,
    client: Option<String>,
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
    let ask = request.ask()?;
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
                client.clone(),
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

    let view = View::new(session.state.stack().clone(), ask.clone());
    let kept = Kept {
        view,
        frames: frames.clone(),
    };
    let found = Found {
        target,
        ask,
        client,
        kept: Arc::new(tokio::sync::Mutex::new(kept)),
    };
    let streamed = Streamed(found.clone());
    let mut delivered = session.state.delivered();
    let mut redefined = false;
    loop {
        // Before the step: what lands during it wakes the loop again.
        let unsaved = super::unsaved::another();
        delivered.borrow_and_update();
        if found.step(redefined, env).await {
            redefined = false;
        }
        // Until it is known where the tab is, so is what was not saved there.
        if !frames.is_closed()
            && let Some(place) = place(&tonk, &found.target, &found.ask, &session)
        {
            for (said, event) in super::unsaved::take(&place).await {
                let mut said = serde_json::json!({ "control": UNSAVED_CONTROL, "reason": said });
                if let Some(event) = event {
                    said["event"] = event.into();
                }
                let _ = frames.send(Bytes::from(said.to_string()));
            }
        }
        let gone = std::pin::pin!(frames.closed());
        let told = std::pin::pin!(defined.recv());
        let moved = std::pin::pin!(delivered.changed());
        let unsaved = std::pin::pin!(unsaved);
        match select(gone, select(unsaved, select(told, moved))).await {
            Either::Right((Either::Left(_), _)) => {}
            Either::Right((Either::Right((Either::Left((Some(_), _)), _)), _)) => redefined = true,
            Either::Right((Either::Right((Either::Right((Ok(()), _)), _)), _)) => {}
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

/// The events taken last, by where each was sent and its id. A page leaves what
/// isn't answered to be sent should it go, so one that was sent may come again.
#[derive(Default)]
struct Taken(VecDeque<TakenEvent>);

struct TakenEvent {
    target: QueryTarget,
    id: String,
    /// Its command is written.
    written: bool,
}

impl Taken {
    /// Far more than are on their way at once.
    const MOST: usize = 1000;

    /// Whether the event wasn't taken yet: it is now.
    fn take(&mut self, target: &QueryTarget, id: &str) -> bool {
        if self.find(target, id).is_some() {
            return false;
        }
        self.0.push_back(TakenEvent {
            target: target.clone(),
            id: id.to_owned(),
            written: false,
        });
        if self.0.len() > Taken::MOST {
            self.0.pop_front();
        }
        true
    }

    fn give_back(&mut self, target: &QueryTarget, id: &str) {
        self.0.retain(|of| of.id != id || of.target != *target);
    }

    fn find(&mut self, target: &QueryTarget, id: &str) -> Option<&mut TakenEvent> {
        let mut taken = self.0.iter_mut();
        taken.find(|of| of.id == id && of.target == *target)
    }
}

fn taken<T>(with: impl FnOnce(&mut Taken) -> T) -> T {
    static TAKEN: Mutex<Taken> = Mutex::new(Taken(VecDeque::new()));
    with(&mut TAKEN.lock())
}

/// `POST /api/repository/{repo}/branch/{branch}/view/fired`
#[wasm_compat]
pub async fn fired(
    State(state): State<AppState>,
    Path(path): Path<QueryPath>,
    client: Option<Extension<ClientId>>,
    lifetime: Option<Extension<FetchLifetime>>,
    Json(request): Json<FiredRequest>,
) -> Result<Response, TonkWorkerError> {
    let target = QueryTarget::of(&state, path).await;
    let client = client.map(|Extension(client)| client);
    if let (QueryTarget::Profile { .. }, Some(client)) = (&target, &client) {
        super::transact::refuse_sealed(&state, client).await?;
    }
    let id = request.id.as_deref().filter(|id| id.len() <= 64);
    if id.is_some_and(|id| !taken(|taken| taken.take(&target, id))) {
        let (nonce, upto) = (request.event.nonce, request.event.after);
        let answer = FiredResponse {
            refused: None,
            nonce,
            upto,
            saved: false,
            gone: false,
        };
        return Ok(Json(answer).into_response());
    }
    let found = known(|views| views.get(&request.event.nonce).cloned());
    let found = found.filter(|found| found.target == target);
    let tonk = state.read().await.clone();
    let done = done(&state, &target, found.as_ref(), &request, client.as_ref()).await;
    if !matches!(done, Ok(Done::Written(..)))
        && let Some(asked) = &request.asked
        && let Ok(ask) = asked.clone().ask()
    {
        let client = client.as_ref().map(|client| client.0.clone());
        let notice = Notice {
            target: target.clone(),
            ask,
            client: client.filter(|client| !client.is_empty()),
            tab: request.tab.clone(),
            said: unsaved(&request.event.fired),
            event: id.map(str::to_owned),
        };
        outlive(lifetime.as_ref(), notice.keep_if_nobody_heard(tonk));
    }
    // Nothing was done where it is neither written nor refused, and the page
    // may send it once more.
    if let (Some(id), Ok(Done::Unknown) | Err(_)) = (id, &done) {
        taken(|taken| taken.give_back(&target, id));
    }
    // It may have been said that it wasn't saved, when it came before.
    if let (Some(id), Ok(Done::Written(..))) = (id, &done) {
        taken(|taken| {
            if let Some(event) = taken.find(&target, id) {
                event.written = true;
            }
        });
        super::unsaved::forget(id).await;
    }
    let answer = match done? {
        Done::Written(answer, effect) => {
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
                let landed = Some(Pending::Landed(*effect));
                run_commands_detached(state, origin, landed, lifetime).await;
            }
            answer
        }
        Done::Refused(answer) => answer,
        Done::Unknown => {
            return Err(TonkWorkerError::NotFound(
                "the view is not kept here any more".into(),
            ));
        }
    };
    Ok(answer)
}

/// What came of an event.
enum Done {
    /// Its command is written; with what performs it, where a provider does.
    Written(Response, Option<Box<Effect>>),
    /// The branch, or what is drawn of it, does not take it.
    Refused(Response),
    /// The view is not kept here, and draws nothing that sends it. Nothing
    /// was done, and a page that is still there asks for the view anew.
    Unknown,
}

/// Do what the event of `request` asks, by the view that is kept as `found` or
/// by one drawn for it. An error is one from before anything is written.
async fn done(
    state: &AppState,
    target: &QueryTarget,
    found: Option<&Found>,
    request: &FiredRequest,
    client: Option<&ClientId>,
) -> Result<Done, TonkWorkerError> {
    let Some(found) = found else {
        return away(state, target, request, client, true).await;
    };
    // The view is drawn for the tab as it is, which may have gone on since the
    // event was made.
    let strays = request.tab.is_some() && {
        let kept = found.kept.lock().await;
        kept.view.command(&request.event).is_err()
    };
    if strays {
        let taken = away(state, target, request, client, false).await?;
        if !matches!(taken, Done::Unknown) {
            return Ok(taken);
        }
    }
    let tonk = state.read().await.clone();
    let mut kept = found.kept.lock().await;
    post(&tonk, found, &mut kept, &request.event, client).await
}

type Turn = Arc<tokio::sync::Mutex<()>>;

/// Events of views that aren't kept are taken one at a time, in the order they
/// came: a field's last text is the last. Each branch has its own turn, since
/// one may wait for the network.
fn turn(target: &QueryTarget) -> Turn {
    static TURNS: Mutex<Vec<(QueryTarget, Turn)>> = Mutex::new(Vec::new());
    let mut turns = TURNS.lock();
    turns.retain(|(of, turn)| of == target || Arc::strong_count(turn) > 1);
    if let Some((_, turn)) = turns.iter().find(|(of, _)| of == target) {
        return turn.clone();
    }
    let turn = Turn::default();
    turns.push((target.clone(), turn.clone()));
    turn
}

/// Take an event of a view that is not kept, as after the browser stopped the
/// worker that did: the view it says it is of is drawn for it alone, as it
/// stood in the tab, and the event is taken if that sends exactly the same.
///
/// So the event writes what this worker drew and nothing else, of a view whose
/// stream the page could have asked for as well.
async fn away(
    state: &AppState,
    target: &QueryTarget,
    request: &FiredRequest,
    client: Option<&ClientId>,
    gone: bool,
) -> Result<Done, TonkWorkerError> {
    let Some(asked) = &request.asked else {
        return Ok(Done::Unknown);
    };
    let ask = asked.clone().ask()?;
    let turn = turn(target);
    let _turn = turn.lock().await;
    // What the page waits for on its stream isn't waited for here.
    if update_pending() || state.read().await.is_retiring() {
        return Ok(Done::Unknown);
    }
    let tonk = state.read().await.clone();
    let env = &tonk.operator;
    match target {
        QueryTarget::Space { repo, .. } => {
            super::adopt::mount_on_first_use(&tonk, state, repo).await;
        }
        QueryTarget::Profile { branch } => {
            if *branch == tonk.active_branch && tonk.profile_hydration.in_progress() {
                return Ok(Done::Unknown);
            }
        }
    }
    let tonk = state.read().await.clone();
    let branch = target.branch(&tonk);
    if branch.migration_pending(env).await.unwrap_or(true) {
        return Ok(Done::Unknown);
    }
    let session = match branch.acquire(env).await {
        Ok(session) => session,
        Err(error) if is_absence(&error) => return Ok(Done::Unknown),
        Err(error) => return Err(failed(&error)),
    };
    let stack = aside(&tonk, &session, target, request.tab.as_ref()).await?;
    let mut view = View::new(stack, ask);
    let drawn = view.step(false, env).await;
    drawn.map_err(|error| failed(&error))?;
    let Some((nonce, after)) = view.stands() else {
        return Ok(Done::Unknown);
    };
    let Event { fired, .. } = request.event.clone();
    let event = Event {
        nonce,
        after,
        fired,
        waited: true,
    };
    let Ok((_, command)) = view.command(&event) else {
        return Ok(Done::Unknown);
    };
    let written = write(&tonk, target, command, client).await?;
    let answer = |refused, saved| FiredResponse {
        refused,
        nonce: request.event.nonce,
        upto: request.event.after,
        saved,
        gone,
    };
    Ok(match written {
        Ok(Written { effect, saved }) => Done::Written(
            Json(answer(None, saved)).into_response(),
            effect.map(Box::new),
        ),
        Err(why) => {
            let answer = Json(answer(Some(why), false));
            Done::Refused((StatusCode::CONFLICT, answer).into_response())
        }
    })
}

/// A stack over the branch of `session` that holds what its own does in
/// memory, with `tab` where it says it was. The tab may be gone, or have
/// gone on to another page: its session is not told.
async fn aside(
    tonk: &TonkState,
    session: &crate::reactor::BranchSession,
    target: &QueryTarget,
    tab: Option<&Tab>,
) -> Result<Stack, TonkWorkerError> {
    let held = session.state.stack().backup();
    let stack = session.handle().stack().restore(held);
    let stack = stack.perform(&tonk.operator).await;
    let stack = stack.map_err(|error| failed(&error))?;
    let site = tab.and_then(|tab| Some((tab, site(&tab.site)?)));
    if let Some((tab, site)) = site
        && let Some(facts) = super::session::tab_at(tonk, session, &site, target, &tab.path).await
    {
        let session = stack.session(&session_layer());
        let session = session.map_err(|error| failed(&error))?;
        session.retain_entities(|entity| *entity != site);
        session.assert(facts).map_err(|error| failed(&error))?;
    }
    Ok(stack)
}

/// `named` as a tab, which is one that a page made up for itself.
fn site(named: &str) -> Option<Entity> {
    named.starts_with(SITE).then(|| named.parse().ok())?
}

/// What the entity of a tab begins with.
const SITE: &str = "site:";

/// The control frame that says what was not saved where the view is drawn.
const UNSAVED_CONTROL: &str = "unsaved";

/// How long a page has to ask for a view anew before it counts as gone.
#[cfg(not(test))]
const HEARD: Duration = Duration::from_secs(3);
#[cfg(test)]
const HEARD: Duration = Duration::from_millis(300);

/// What is to be said of an event that was not taken.
struct Notice {
    target: QueryTarget,
    ask: Ask,
    client: Option<String>,
    tab: Option<Tab>,
    said: String,
    event: Option<String>,
}

impl Notice {
    /// Keep it for whoever opens the view next, unless the page the event is
    /// of shows the view still: that one says it itself, or sends it again.
    async fn keep_if_nobody_heard(self, tonk: TonkState) {
        // One that is closed asks for nothing, and the browser may be next.
        let mut left = HEARD;
        while !left.is_zero() && !is_closed(self.client.as_deref()).await {
            let some = left.min(Duration::from_millis(250));
            let _ = crate::sleep(some).await;
            left -= some;
        }
        let theirs = known(|views| views.values().cloned().collect::<Vec<_>>());
        for found in theirs {
            let same = found.target == self.target && found.ask == self.ask;
            if same && found.client == self.client && !found.kept.lock().await.frames.is_closed() {
                if let Some(event) = &self.event {
                    super::unsaved::forget(event).await;
                }
                return;
            }
        }
        let path = self.tab.as_ref().map(|tab| (&tab.site, tab.path.as_str()));
        let of = |site: &Entity| {
            let (of, path) = path?;
            (site.as_str() == of).then(|| path.to_owned())
        };
        if let Some(place) = placed(&tonk, &self.target, &self.ask, of) {
            super::unsaved::keep(place, &self.said, self.event.clone()).await;
            // It may have come again and been saved meanwhile.
            let written = |id: &String| {
                taken(|taken| taken.find(&self.target, id).is_some_and(|of| of.written))
            };
            if let Some(event) = self.event.as_ref().filter(|id| written(id)) {
                super::unsaved::forget(event).await;
            }
        }
    }
}

/// Whether the browser holds the page `client` no more.
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
async fn is_closed(client: Option<&str>) -> bool {
    use wasm_bindgen::JsCast as _;

    let global = js_sys::global().dyn_into::<web_sys::ServiceWorkerGlobalScope>();
    let (Ok(global), Some(client)) = (global, client) else {
        return false;
    };
    let found = wasm_bindgen_futures::JsFuture::from(global.clients().get(client)).await;
    found.is_ok_and(|found| found.is_undefined())
}

/// Whether the page `client` is gone, which only a browser says.
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
async fn is_closed(_: Option<&str>) -> bool {
    false
}

/// What a person is told of `fired`, which was not taken.
fn unsaved(fired: &Fired) -> String {
    let texts = fired.data.iter().filter_map(|datum| match datum {
        Datum::Text(text) if !text.is_empty() => Some(format!("“{text}”")),
        _ => None,
    });
    let texts: Vec<_> = texts.collect();
    if !texts.is_empty() {
        return format!("This was not saved: {}", texts.join(", "));
    }
    // One whose answer was lost comes without what it sends.
    match fired.command {
        Some(_) => "A change made here was not saved.".into(),
        None => "A change made here may not have been saved.".into(),
    }
}

/// Where the view `ask` asks for is shown, as the next page has it too;
/// `None` while it is not known where its tab is.
fn place(
    tonk: &TonkState,
    target: &QueryTarget,
    ask: &Ask,
    session: &crate::reactor::BranchSession,
) -> Option<String> {
    placed(tonk, target, ask, |site| {
        let path = "xyz.tonk.site/path".parse().ok()?;
        let path = Selector::new().the(path).of(site.clone());
        let held = session.state.session().scan(&path);
        held.into_iter().find_map(|fact| match fact.is {
            Value::String(path) => Some(path),
            _ => None,
        })
    })
}

/// [`place`], where `path` says which page a tab shows: no other tab has its
/// entity.
fn placed(
    tonk: &TonkState,
    target: &QueryTarget,
    ask: &Ask,
    path: impl FnOnce(&Entity) -> Option<String>,
) -> Option<String> {
    let (repo, branch) = match target {
        QueryTarget::Space { repo, branch } => (Some(repo), branch),
        QueryTarget::Profile { branch } => (None, branch),
    };
    let of = match &ask.entity {
        Some(entity) if entity.as_str().starts_with(SITE) => Some(path(entity)?),
        entity => entity.as_ref().map(|entity| entity.to_string()),
    };
    let model = ask.model.trim_start_matches(':');
    let profile = tonk.profile.did().to_string();
    let place = serde_json::json!([profile, repo, branch, model, ask.view, ask.relation, of]);
    Some(place.to_string())
}

/// Run `future` though the request is answered: a browser may stop a worker
/// that has none to answer.
fn outlive<F>(lifetime: Option<&Extension<FetchLifetime>>, future: F)
where
    F: std::future::Future<Output = ()> + dialog_common::ConditionalSend + 'static,
{
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    if let Some(Extension(lifetime)) = lifetime {
        let promise = wasm_bindgen_futures::future_to_promise(async move {
            future.await;
            Ok(wasm_bindgen::JsValue::UNDEFINED)
        });
        if let Err(error) = lifetime.extend(&promise) {
            tonk_common::log!("the worker may stop before all is kept: {error:?}");
        }
        return;
    }
    let _ = lifetime;
    spawn_detached(future);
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
/// came of it.
async fn post(
    tonk: &TonkState,
    found: &Found,
    kept: &mut Kept,
    request: &Event,
    client: Option<&ClientId>,
) -> Result<Done, TonkWorkerError> {
    let (fired, command) = match kept.view.command(request) {
        Ok(sent) => sent,
        Err(why) => return Ok(Done::Refused(kept.refuse(request, why))),
    };
    let Written { effect, saved } = match write(tonk, &found.target, command, client).await? {
        Ok(written) => written,
        Err(why) => return Ok(Done::Refused(kept.refuse(request, why))),
    };
    // The command is written: nothing after it is a refusal.
    match kept.view.landed(&fired, &tonk.operator).await {
        Ok(Some(frame)) => found.send(kept, &frame),
        Ok(None) => {}
        Err(error) => tonk_common::log!("a view is not drawn after its event: {error}"),
    }
    let answer = kept.answer(request, None, saved);
    Ok(Done::Written(answer, effect.map(Box::new)))
}

/// What a command left when it was written.
struct Written {
    /// What performs it, where a provider does.
    effect: Option<Effect>,
    /// Whether it changed what the branch holds.
    saved: bool,
}

/// Write `command` on the branch at `target`; or why the branch refuses it.
async fn write(
    tonk: &TonkState,
    target: &QueryTarget,
    command: Syntax,
    client: Option<&ClientId>,
) -> Result<Result<Written, String>, TonkWorkerError> {
    let env = &tonk.operator;
    let branch = target.branch(tonk);
    // What is drawn while a space waits to be moved goes when it is moved,
    // with all that was written to it.
    if let Err(refused) = branch.may_write() {
        return Ok(Err(refused.to_string()));
    }
    let session = branch.acquire(env).await;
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
        Err(error) => return Ok(Err(error.to_string())),
    };
    session.poll(env).await;
    let after = Some(landed.revision);
    let trees = [&before, &after].map(|at| at.as_ref().map(|at| at.tree.clone()));
    let saved = trees[0] != trees[1];
    if let (QueryTarget::Space { repo, .. }, true) = (target, saved) {
        tonk.sync_queue.mark_dirty(repo, super::sync::now_millis());
    }
    let (QueryTarget::Space { branch, .. } | QueryTarget::Profile { branch }) = target;
    super::transact::announce_local_commit(branch, &before, &after);
    let effect = landed.effect;
    Ok(Ok(Written { effect, saved }))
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

    /// A view of the branch that shows a space while it waits to be moved is
    /// drawn, and what is done in it is refused and written nowhere: that
    /// branch goes once the space is moved.
    #[dialog_common::test]
    async fn it_writes_nothing_where_a_space_is_there_to_be_read_only() {
        let host = Host::holding(&format!("{TODO}\n{CARD}")).await;
        let repo = host.at.split('/').nth(3).expect("a space").to_owned();
        let aside = "tonk-reading-0123456789abcdef";
        {
            let tonk = host.state.read().await;
            let of = tonk.reactor.repository(&repo);
            let main = of.branch("main").acquire(&tonk.operator).await;
            let head = main.expect("it opens").handle().revision();
            let shown = of.branch(aside).acquire(&tonk.operator).await;
            let shown = shown.expect("it opens").handle().clone();
            let reset = shown.reset(head.expect("it holds the todo"));
            reset.perform(&tonk.operator).await.expect("it is reset");
        }
        let reads = Host {
            state: host.state.clone(),
            app: host.app.clone(),
            at: format!("/api/repository/{repo}/branch/{aside}"),
        };
        let mut page = reads.view("todo:1").await;
        let drawn = page.drawn().await;
        assert_eq!(value(&drawn), Some("Milk"));

        let answer = reads.typed(&drawn, count(&drawn), "Oats").await;
        assert_eq!(answer.status(), StatusCode::CONFLICT);
        let answer = json(answer).await;
        let why = answer["refused"].as_str().expect("it says why");
        assert!(why.contains("can only be read here"), "{why}");
        assert!(answer.get("saved").is_none(), "{answer}");
        for host in [&reads, &host] {
            let asked = host.rows("(select (todo:1 :todo/title ?title))").await;
            assert_eq!(asked, [r#"(todo:1 :todo/title "Milk")"#]);
        }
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
        // Nor where it says what the view is drawn by.
        let mut told = event.clone();
        told["asked"] = card("todo:1");
        let answer = host.post(&at, told.to_string(), Some("guest")).await;
        assert_eq!(answer.status(), StatusCode::FORBIDDEN);
        let answer = host.post(&at, event.to_string(), Some("page")).await;
        assert_eq!(answer.status(), StatusCode::NOT_FOUND, "it is let in");
    }

    const BOARD: &str = r#"(concept :tonk/load :the xyz.tonk/load :as {:path text})
(concept :page/path :the router.dialog/path :as any)
(concept :route/at :the router.dialog/at :as any)
(concept :route/path :the router.dialog/route :as any)
(rule (deduce (?tab :route/path ?path)) (?tab :route/at ?path :in :session))
(concept :todo/board :the app.todo/board :as any)
(concept :board-view/ui :the app.todo.board.view/ui :as {:html any})
(assert (:todo/board :page/path* '[:board]))
(concept :todo/other :the app.todo/other :as any)
(assert (:todo/other :page/path* '[:other ?part]))
(concept :site/part :the xyz.tonk.site/part :as text)
(view/html (?tab :board-view/ui ?view)
  (?tab :route/path [:board])
  (unless (?tab :site/part _ :in :session))
  (todo:1 :todo/title ?title)
  (?view = [:input {:value ?title
                    :oninput (:todo/rename! {:todo todo:1 :title .target.value})}]))"#;

    /// `fired` as a page sends it that no worker draws for any more.
    fn stranded(fired: &Value, asked: &Value) -> Value {
        json!({ "nonce": "1", "after": 4, "fired": fired, "asked": asked })
    }

    fn card(entity: &str) -> Value {
        json!({ "model": "app.todo/title", "view": "ui", "entity": entity, "why": true,
                "wire": VERSION })
    }

    /// What typing `text` in the first field that `drawn` draws fires.
    fn typing(drawn: &Value, text: &str) -> Value {
        let event = &elements(drawn).next().expect("a field")["events"][0];
        json!({ "binding": event["binding"], "data": [{ "Text": text }],
                "command": event["command"] })
    }

    impl Host {
        async fn fire(&self, event: &Value, client: Option<&str>) -> Response {
            let at = format!("{}/view/fired", self.at);
            self.post(&at, event.to_string(), client).await
        }

        async fn titles(&self) -> Vec<String> {
            self.rows("(select (?todo :todo/title ?title))").await
        }
    }

    /// The browser stopped the worker, and the tab was closed before another
    /// could draw it anything.
    #[dialog_common::test]
    async fn it_takes_an_event_of_a_view_it_does_not_keep() {
        let host = Host::holding(&format!("{TODO}\n{CARD}")).await;
        let drawn = host.view("todo:1").await.drawn().await;
        let event = stranded(&typing(&drawn, "Oats"), &card("todo:1"));
        let answer = host.fire(&event, None).await;
        assert_eq!(answer.status(), StatusCode::OK);
        let expected = json!({ "nonce": "1", "upto": 4, "saved": true, "gone": true });
        assert_eq!(json(answer).await, expected);
        assert_eq!(host.titles().await, [r#"(todo:1 :todo/title "Oats")"#]);
    }

    /// A page can have nothing written that this worker doesn't draw: not what
    /// is said to be posted, and not what another entity's view posts.
    #[dialog_common::test]
    async fn it_takes_nothing_that_the_view_does_not_draw() {
        let host = Host::holding(&format!("{TODO}\n{CARD}")).await;
        host.write(r#"(assert (todo:2 :todo/title "Tea"))"#).await;
        let before = host.titles().await;
        let drawn = host.view("todo:1").await.drawn().await;
        let fired = typing(&drawn, "Oats");
        let with = |name: &str, value: Value| {
            let mut fired = fired.clone();
            fired[name] = value;
            fired
        };
        let asked = card("todo:1");
        let unread = json!({ "model": "app.todo/none", "entity": "todo:1", "wire": VERSION });
        let mut bare = stranded(&fired, &asked);
        bare.as_object_mut().expect("an object").remove("asked");
        for (event, why) in [
            (stranded(&fired, &card("todo:2")), "another's"),
            (
                stranded(&with("command", json!("other")), &asked),
                "no such",
            ),
            (stranded(&with("command", json!(null)), &asked), "unsaid"),
            (stranded(&fired, &unread), "no such view"),
            (bare, "of a view that isn't said"),
        ] {
            let answer = host.fire(&event, None).await;
            assert_eq!(answer.status(), StatusCode::NOT_FOUND, "{why}");
        }
        assert_eq!(host.titles().await, before);

        let old = json!({ "model": "app.todo/title", "entity": "todo:1", "wire": VERSION + 1 });
        let answer = host.fire(&stranded(&fired, &old), None).await;
        assert_eq!(answer.status(), StatusCode::BAD_REQUEST);
        assert_eq!(host.titles().await, before);
    }

    /// The last thing typed is what is kept, though each is drawn for alone.
    #[dialog_common::test]
    async fn it_takes_what_a_page_left_in_order() {
        let host = Host::holding(&format!("{TODO}\n{CARD}")).await;
        let drawn = host.view("todo:1").await.drawn().await;
        let texts = ["O", "Oa", "Oat", "Oats"];
        let events = texts.map(|text| stranded(&typing(&drawn, text), &card("todo:1")));
        let mut at = host.at.split('/').skip(3);
        let mut name = || at.next().map(str::to_owned).expect("a name");
        let (repo, _, branch) = (name(), name(), name());
        let turn = turn(&QueryTarget::Space { repo, branch });
        let before = turn.lock().await;
        let answers = events.iter().map(|event| host.fire(event, None));
        let answers = futures_util::future::join_all(answers);
        let waited = async {
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
            assert_eq!(host.titles().await, [r#"(todo:1 :todo/title "Milk")"#]);
            drop(before);
        };
        for answer in futures_util::join!(answers, waited).0 {
            assert_eq!(answer.status(), StatusCode::OK);
        }
        assert_eq!(host.titles().await, [r#"(todo:1 :todo/title "Oats")"#]);
    }

    /// A page of a tab is drawn as the tab stood, wherever it is by now, and
    /// the session isn't told of a tab that may be gone.
    #[dialog_common::test]
    async fn it_draws_a_page_where_its_tab_was() {
        let host = Host::holding(&format!("{TODO}\n{BOARD}")).await;
        let asked = json!({ "model": "app.todo/board", "entity": "site:1", "wire": VERSION });
        let load = async |path: &str| {
            let load = json!({ "invoke": { "command": ":tonk/load", "this": "site:1",
                                           "record": { "path": path } } });
            let at = format!("{}/transact", host.at);
            let answer = host.post(&at, load.to_string(), None).await;
            assert_eq!(answer.status(), StatusCode::OK, "{:?}", json(answer).await);
        };
        load("/board").await;
        let at = format!("{}/view", host.at);
        let answer = host.post(&at, asked.to_string(), None).await;
        let mut page = Page {
            body: answer.into_body(),
            held: Vec::new(),
        };
        let mut drawn = page.drawn().await;
        while value(&drawn).is_none() {
            drawn = page.drawn().await;
        }
        drop(page);
        let there = "(select (site:1 :route/path ?path))";
        let before = host.rows(there).await;
        load("/other/one").await;
        let elsewhere = host.rows(there).await;
        assert_ne!(elsewhere, before, "the tab has gone on");

        let mut event = stranded(&typing(&drawn, "Oats"), &asked);
        assert_eq!(
            host.fire(&event, None).await.status(),
            StatusCode::NOT_FOUND
        );
        for (tab, status) in [
            (
                json!({ "site": "site:1", "path": "/other/one" }),
                StatusCode::NOT_FOUND,
            ),
            (
                json!({ "site": "site:2", "path": "/board" }),
                StatusCode::NOT_FOUND,
            ),
            (
                json!({ "site": "site:1", "path": "/board" }),
                StatusCode::OK,
            ),
        ] {
            event["tab"] = tab;
            assert_eq!(host.fire(&event, None).await.status(), status, "{event}");
        }
        assert_eq!(host.titles().await, [r#"(todo:1 :todo/title "Oats")"#]);
        assert_eq!(host.rows(there).await, elsewhere);

        // So it is where the view is kept still, which the page isn't told to
        // ask for anew.
        load("/board").await;
        let answer = host.post(&at, asked.to_string(), None).await;
        let mut page = Page {
            body: answer.into_body(),
            held: Vec::new(),
        };
        let mut drawn = page.drawn().await;
        while value(&drawn).is_none() {
            drawn = page.drawn().await;
        }
        let nonce = drawn["nonce"].clone();
        assert!(!nonce.is_null(), "{drawn}");
        load("/other/one").await;
        while host.rows(there).await != elsewhere {}
        page.next().await.expect("the view draws nothing here");
        let mut event = stranded(&typing(&drawn, "Rye"), &asked);
        (event["nonce"], event["after"]) = (nonce, json!(1));
        event["waited"] = json!(true);
        event["tab"] = json!({ "site": "site:1", "path": "/other/one" });
        let answer = host.fire(&event, None).await;
        assert_eq!(answer.status(), StatusCode::CONFLICT);
        event["tab"] = json!({ "site": "site:1", "path": "/board" });
        let answer = host.fire(&event, None).await;
        assert_eq!(answer.status(), StatusCode::OK);
        assert_eq!(json(answer).await["gone"], Value::Null);
        assert_eq!(host.titles().await, [r#"(todo:1 :todo/title "Rye")"#]);
    }

    /// What a page left as it went may come beside what it sent: a move up is
    /// made once. One that nothing was done for is taken as it comes again.
    #[dialog_common::test]
    async fn it_takes_an_event_that_comes_twice_once() {
        let host = Host::holding(&format!("{TODO}\n{CARD}")).await;
        let drawn = host.view("todo:1").await.drawn().await;
        let sent = |text: &str, id: &str| {
            let mut event = stranded(&typing(&drawn, text), &card("todo:1"));
            event["id"] = json!(id);
            event
        };
        let first = sent("Oats", "one");
        assert_eq!(host.fire(&first, None).await.status(), StatusCode::OK);
        let later = sent("Rye", "two");
        assert_eq!(host.fire(&later, None).await.status(), StatusCode::OK);
        let again = host.fire(&first, None).await;
        assert_eq!(again.status(), StatusCode::OK);
        assert_eq!(json(again).await["saved"], Value::Null);
        let titles = [r#"(todo:1 :todo/title "Rye")"#];
        assert_eq!(host.titles().await, titles);

        let mut unknown = sent("Tea", "three");
        unknown["asked"] = card("todo:none");
        let answer = host.fire(&unknown, None).await;
        assert_eq!(answer.status(), StatusCode::NOT_FOUND);
        let known = sent("Tea", "three");
        assert_eq!(host.fire(&known, None).await.status(), StatusCode::OK);
        let titles = [r#"(todo:1 :todo/title "Tea")"#];
        assert_eq!(host.titles().await, titles);
    }

    /// The next page that shows the same is told what was refused once its
    /// page was gone, and only that one.
    #[dialog_common::test]
    async fn it_tells_the_next_page_what_was_not_saved() {
        let host = Host::holding(&format!("{TODO}\n{CARD}")).await;
        let drawn = host.view("todo:1").await.drawn().await;
        let event = stranded(&typing(&drawn, "Oats"), &card("todo:1"));
        host.write("(retract (todo:1 :todo/title \"Milk\"))").await;
        let answer = host.fire(&event, Some("closed")).await;
        assert_eq!(answer.status(), StatusCode::NOT_FOUND);
        tokio::time::sleep(HEARD * 3).await;

        let told = async |entity: &str| notice(&mut host.view(entity).await).await;
        assert_eq!(told("todo:2").await, None);
        let said = json!({ "control": "unsaved", "reason": "This was not saved: “Oats”" });
        assert_eq!(told("todo:1").await, Some(said));
        assert_eq!(told("todo:1").await, None, "it is said once");
    }

    /// A page may be long in sending an event again that nothing was done for.
    /// Once it is saved, nobody is told that it wasn't.
    #[dialog_common::test]
    async fn it_says_nothing_of_what_was_saved_after_all() {
        let host = Host::holding(&format!("{TODO}\n{CARD}")).await;
        let drawn = host.view("todo:1").await.drawn().await;
        let sent = |text: &str, id: &str| {
            let mut event = stranded(&typing(&drawn, text), &card("todo:1"));
            event["id"] = json!(id);
            event
        };
        let unknown = |event: &Value| {
            let mut event = event.clone();
            event["fired"]["command"] = json!("other");
            event
        };
        // Said already, and not said yet.
        for (text, id, wait) in [("Oats", "late", HEARD * 3), ("Rye", "soon", HEARD / 10)] {
            let event = sent(text, id);
            let answer = host.fire(&unknown(&event), Some("there")).await;
            assert_eq!(answer.status(), StatusCode::NOT_FOUND);
            tokio::time::sleep(wait).await;
            let answer = host.fire(&event, Some("there")).await;
            assert_eq!(answer.status(), StatusCode::OK);
            tokio::time::sleep(HEARD * 3).await;
            assert_eq!(notice(&mut host.view("todo:1").await).await, None, "{id}");
        }
        assert_eq!(host.titles().await, [r#"(todo:1 :todo/title "Rye")"#]);
    }

    /// A page that is loaded again is there before it counts as gone.
    #[dialog_common::test]
    async fn it_tells_a_page_that_is_open_already() {
        let host = Host::holding(&format!("{TODO}\n{CARD}")).await;
        let drawn = host.view("todo:1").await.drawn().await;
        let mut event = stranded(&typing(&drawn, "Oats"), &card("todo:1"));
        event["id"] = json!("one");
        event["fired"]["command"] = json!("other");
        let answer = host.fire(&event, Some("closed")).await;
        assert_eq!(answer.status(), StatusCode::NOT_FOUND);
        let mut page = host.view("todo:1").await;
        page.drawn().await;
        let said = json!({
            "control": "unsaved", "reason": "This was not saved: “Oats”", "event": "one",
        });
        assert_eq!(notice(&mut page).await, Some(said));
    }

    /// What `page` is told was not saved, if it is soon.
    async fn notice(page: &mut Page) -> Option<Value> {
        let notice = async {
            loop {
                let frame = page.next().await.expect("the stream goes on");
                if frame["control"] == UNSAVED_CONTROL {
                    return frame;
                }
            }
        };
        tokio::time::timeout(HEARD * 5, notice).await.ok()
    }

    /// A page that is there says itself what became of an event of its.
    #[dialog_common::test]
    async fn it_keeps_nothing_of_what_the_page_hears() {
        let host = Host::holding(&format!("{TODO}\n{CARD}")).await;
        let mut page = host.view("todo:1").await;
        let drawn = page.drawn().await;
        let mut event = stranded(&typing(&drawn, "Oats"), &card("todo:1"));
        event["fired"]["command"] = json!("other");
        let answer = host.fire(&event, None).await;
        assert_eq!(answer.status(), StatusCode::NOT_FOUND);
        assert_eq!(notice(&mut page).await, None);
        let mut next = host.view("todo:1").await;
        next.drawn().await;
        assert!(tokio::time::timeout(HEARD, next.next()).await.is_err());
    }

    /// What a handler sends may hold a value of the row. Where that changed
    /// while the worker was away, the person acted on another, and the event
    /// goes to nothing else that is drawn either.
    #[dialog_common::test]
    async fn it_takes_no_event_that_sends_what_has_changed() {
        let host = Host::holding(&format!("{TODO}\n{SWAP}")).await;
        let drawn = host.view("todo:1").await.drawn().await;
        let fired = |drawn: &Value| {
            let event = &elements(drawn).next().expect("a button")["events"][0];
            json!({ "binding": event["binding"], "data": [], "command": event["command"] })
        };
        let event = stranded(&fired(&drawn), &card("todo:1"));
        host.write(r#"(assert (todo:1 :todo/title "Tea"))"#).await;
        let answer = host.fire(&event, None).await;
        assert_eq!(answer.status(), StatusCode::NOT_FOUND);
        assert_eq!(host.titles().await, [r#"(todo:1 :todo/title "Tea")"#]);

        let drawn = host.view("todo:1").await.drawn().await;
        let event = stranded(&fired(&drawn), &card("todo:1"));
        assert_eq!(host.fire(&event, None).await.status(), StatusCode::OK);
        let twice = [
            r#"(todo:1 :todo/title "Tea")"#,
            r#"(todo:2 :todo/title "Tea")"#,
        ];
        assert_eq!(host.titles().await, twice);
    }

    const SWAP: &str = r#"(concept :todo-view/ui :the app.todo.title.view/ui :as {:html any})
(view/html (?this :todo-view/ui ?view)
  (?this :todo/title ?title)
  (?view = [:button {:onclick (:todo/rename! {:todo todo:2 :title ?title})} "copy"]))"#;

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
