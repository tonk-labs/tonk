//! Demo (notation tour): a notebook cell written in the Dialog notation,
//! posted to the existing `/evaluate` route with its own content type.
//!
//! No route is added. A ```notation cell in `<tonk-notebook>` posts
//! `{source, context}` as `application/x-dialog-notation+json`; the
//! `/evaluate` handler hands such a body here instead of to the
//! asserted-notation evaluator. The cell is evaluated by
//! `tonk_analyzer::notation::tour` against the branch's own handle, under
//! the branch's writer lock as `/evaluate` commits, and what it committed
//! is announced the way `/evaluate` announces a commit, so every open
//! page sees it.
//!
//! Demo scaffolding: delete this file, its `mod` line in `router.rs` and
//! the branch at the top of `evaluate::evaluate` to remove it.

use ::axum::Json;
use ::axum::http::HeaderMap;
use ::axum::http::header::CONTENT_TYPE as CONTENT_TYPE_HEADER;
use ::axum::response::{IntoResponse as _, Response};
use bytes::Bytes;
use tonk_analyzer::notation::tour::{Answer, Cell, Prepared, prepare};

use super::AppState;
use crate::TonkWorkerError;
use crate::broadcast::{Notification, broadcast};

/// The content type a notation cell posts.
pub(super) const CONTENT_TYPE: &str = "application/x-dialog-notation+json";

/// Whether a request to `/evaluate` is a notation cell.
pub(super) fn is_cell(headers: &HeaderMap) -> bool {
    headers
        .get(CONTENT_TYPE_HEADER)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.starts_with(CONTENT_TYPE))
}

/// Evaluate one notation cell on `repo`'s `branch`, or apply an event a
/// watched view's page fired (`{"notation_fired": {"live", "fired"}}`).
pub(super) async fn evaluate(
    state: &AppState,
    repo: &str,
    branch: &str,
    transact: bool,
    body: &Bytes,
) -> Result<Response, TonkWorkerError> {
    if let Some(fired) = fired_request(body) {
        return fire(fired).await;
    }
    let cell: Cell = serde_json::from_slice(body)
        .map_err(|error| TonkWorkerError::Router(format!("a notation cell: {error}")))?;
    let tonk = state.read().await.clone();
    super::adopt::mount_on_first_use(&tonk, state, repo).await;
    let reference = tonk.reactor.repository(repo).branch(branch);
    reference
        .migrate_once(&tonk.operator)
        .await
        .map_err(|error| TonkWorkerError::Internal(format!("migrating the branch: {error}")))?;
    let session = reference
        .acquire(&tonk.operator)
        .await
        .map_err(|error| TonkWorkerError::NotFound(error.to_string()))?;
    let answer = run_cell(&tonk, &session, repo, branch, prepare(&cell), transact).await;
    Ok(Json(answer).into_response())
}

/// Stage a checked cell into the branch's stack and, where it writes and
/// `transact` says so, commit it, under the writer lock `/evaluate` and
/// every reactor commit take: a cell's commit is a commit like any other.
/// What it committed is announced as `/evaluate` announces a commit.
async fn run_cell(
    tonk: &crate::worker::TonkState,
    session: &crate::reactor::BranchSession,
    repo: &str,
    branch: &str,
    mut prepared: Prepared,
    transact: bool,
) -> Answer {
    let started = web_time::Instant::now();
    let (answer, effect) = {
        let _committing = session.transactor().lock().await;
        let handle = session.handle().clone();
        let _ = handle.refresh(&tonk.operator).await;
        // dialog-notation's driver stages the cell into the stack's
        // transaction, each `when` read through what the forms before it
        // staged; a dry run drops it uncommitted.
        let stack = session.state.stack();
        match prepared.stage(stack.transaction(), &tonk.operator).await {
            Some(transaction) if transact && prepared.writes() => {
                let committed = match transaction.commit().perform(&tonk.operator).await {
                    Ok(batch) => batch.publish().perform(&tonk.operator).await,
                    Err(error) => Err(error),
                };
                match committed {
                    Ok(report) => {
                        let effect = report.effect();
                        let _ = handle.refresh(&tonk.operator).await;
                        (
                            prepared.finish(&handle, true, &tonk.operator).await,
                            Some(effect),
                        )
                    }
                    Err(error) => (prepared.failed(error.to_string()), None),
                }
            }
            _ => (prepared.finish(&handle, false, &tonk.operator).await, None),
        }
    };
    tonk_common::log!(
        "notation cell on {repo}/{branch}: {} form(s), wrote {}, {:?}",
        answer.forms.len(),
        answer.wrote,
        started.elapsed()
    );
    if answer.wrote {
        // Announce it as `/evaluate` does, so open subscriptions re-read.
        session.poll(&tonk.operator).await;
        tonk.reactor.run_scheduled_polls(&tonk.operator).await;
        if let Some(revision) = session.handle().revision() {
            let notification = Notification {
                branch: branch.to_owned(),
                revision,
            };
            broadcast(
                &format!("/api/repository/{repo}/branch/{branch}"),
                &notification,
            );
            broadcast(crate::broadcast::LOCAL_COMMIT_CHANNEL, &notification);
        }
        tonk.sync_queue.mark_dirty(repo, super::sync::now_millis());
        let _ = effect;
    }
    answer
}

/// An event a watched view's page fired: the view it was drawn by (the
/// id its stream's frames carry as `live`) and what the page sent back.
#[derive(serde::Deserialize)]
struct FiredRequest {
    live: u64,
    fired: tonk_analyzer::notation::tour::Fired,
}

fn fired_request(body: &[u8]) -> Option<FiredRequest> {
    #[derive(serde::Deserialize)]
    struct Body {
        notation_fired: FiredRequest,
    }
    serde_json::from_slice::<Body>(body)
        .ok()
        .map(|body| body.notation_fired)
}

/// What a fired event asks of the loop that keeps its view, and where the
/// loop answers.
type Firing = (
    tonk_analyzer::notation::tour::Fired,
    tokio::sync::oneshot::Sender<Result<Answer, String>>,
);

thread_local! {
    /// Each watched view's loop, by the id its frames carry: where a
    /// fired event is sent. A loop takes its entry out when it ends.
    static LIVE_VIEWS: std::cell::RefCell<std::collections::HashMap<u64, tokio::sync::mpsc::UnboundedSender<Firing>>> =
        std::cell::RefCell::new(std::collections::HashMap::new());
    static NEXT_LIVE: std::cell::Cell<u64> = const { std::cell::Cell::new(1) };
}

/// Hand a fired event to the loop that keeps its view, and answer what
/// the command it built did. A view no loop keeps any more is told so.
async fn fire(request: FiredRequest) -> Result<Response, TonkWorkerError> {
    let loop_of = LIVE_VIEWS.with(|views| views.borrow().get(&request.live).cloned());
    let Some(loop_of) = loop_of else {
        return Err(TonkWorkerError::NotFound(format!(
            "no watched view {} is kept here",
            request.live
        )));
    };
    let (reply, answered) = tokio::sync::oneshot::channel();
    loop_of
        .send((request.fired, reply))
        .map_err(|_| TonkWorkerError::NotFound("the watched view has ended".into()))?;
    match answered.await {
        Ok(Ok(answer)) => Ok(Json(answer).into_response()),
        Ok(Err(refused)) => Err(TonkWorkerError::Router(refused)),
        Err(_) => Err(TonkWorkerError::NotFound(
            "the watched view has ended".into(),
        )),
    }
}

/// A "Watch live" subscription's body: `{"notation_live": {source,
/// context}}`, posted to the branch's query route by the cell.
pub(super) fn live_request(body: &[u8]) -> Option<Cell> {
    #[derive(serde::Deserialize)]
    struct Live {
        notation_live: Cell,
    }
    serde_json::from_slice::<Live>(body)
        .ok()
        .map(|live| live.notation_live)
}

/// The frames of a watched view cell: the first draws the view whole,
/// and each later one is what moved, sent when the branch settles after
/// a commit, a pull or an overlay change. Each frame carries the view's
/// id as `live`, for the events its page fires. The stream ends when the
/// page lets go of it.
pub(super) fn live_frames(
    tonk: crate::worker::TonkState,
    session: crate::reactor::BranchSession,
    repo: String,
    branch: String,
    cell: Cell,
) -> Result<tokio::sync::mpsc::UnboundedReceiver<Bytes>, String> {
    let mut live = tonk_analyzer::notation::tour::watch_cell(session.handle(), &cell)?;
    let settled = session.state.settled();
    let (sender, receiver) = tokio::sync::mpsc::unbounded_channel::<Bytes>();
    let (firing, fired) = tokio::sync::mpsc::unbounded_channel::<Firing>();
    let id = NEXT_LIVE.with(|next| {
        let id = next.get();
        next.set(id + 1);
        id
    });
    LIVE_VIEWS.with(|views| views.borrow_mut().insert(id, firing));
    spawn_live(async move {
        let watching = Watching {
            live: &mut live,
            tonk: &tonk,
            session: &session,
            repo: &repo,
            branch: &branch,
        };
        run_live(watching, id, settled, sender, fired).await;
        LIVE_VIEWS.with(|views| views.borrow_mut().remove(&id));
    });
    Ok(receiver)
}

/// What the live loop keeps: a watched view, or in a test a stand-in.
trait Frames {
    /// What moved since the last call, as one frame; `None` when nothing
    /// did.
    async fn frame(&mut self) -> Result<Option<serde_json::Value>, String>;

    /// Apply an event the view's page fired: build its command through
    /// the view's mount and commit it as a cell is committed.
    async fn fire(&mut self, fired: tonk_analyzer::notation::tour::Fired)
    -> Result<Answer, String>;
}

/// A watched view cell on a branch session.
struct Watching<'a> {
    live: &'a mut tonk_analyzer::notation::tour::LiveCell,
    tonk: &'a crate::worker::TonkState,
    session: &'a crate::reactor::BranchSession,
    repo: &'a str,
    branch: &'a str,
}

impl Frames for Watching<'_> {
    async fn frame(&mut self) -> Result<Option<serde_json::Value>, String> {
        self.live.poll(&self.tonk.operator).await
    }

    async fn fire(
        &mut self,
        fired: tonk_analyzer::notation::tour::Fired,
    ) -> Result<Answer, String> {
        let prepared = self.live.fired(&fired)?;
        Ok(run_cell(
            self.tonk,
            self.session,
            self.repo,
            self.branch,
            prepared,
            true,
        )
        .await)
    }
}

/// Keep `live` current on `sender`: a frame now, then one each time the
/// branch settles, until the page lets go or the view fails; and apply
/// each event its page fires, as it arrives.
///
/// The settle is marked seen before the frame is built, so one that
/// lands while it is built wakes the loop again at once: no commit waits
/// for another to be drawn. Every way the branch moves settles it (the
/// cell's own route, `/evaluate`, `/transact`, a pull, an overlay stamp,
/// an event applied here), as the branch's ordinary subscriptions rely
/// on, so there is no fallback tick.
async fn run_live(
    mut live: impl Frames,
    id: u64,
    mut settled: tokio::sync::watch::Receiver<u64>,
    sender: tokio::sync::mpsc::UnboundedSender<Bytes>,
    mut fired: tokio::sync::mpsc::UnboundedReceiver<Firing>,
) {
    use futures_util::future::{Either, select};
    loop {
        settled.borrow_and_update();
        let started = web_time::Instant::now();
        match live.frame().await {
            Ok(Some(mut frame)) => {
                frame["took_ms"] = serde_json::json!(started.elapsed().as_secs_f64() * 1000.0);
                frame["live"] = serde_json::json!(id);
                if sender.send(Bytes::from(frame.to_string())).is_err() {
                    return;
                }
            }
            Ok(None) => {}
            Err(error) => {
                let frame = serde_json::json!({ "kind": "notation-view", "error": error });
                let _ = sender.send(Bytes::from(frame.to_string()));
                return;
            }
        }
        // Wait for the branch to settle, an event to fire, or the page to
        // let go. An event's commit settles the branch, so its frame is
        // the next one built.
        loop {
            let next = std::pin::pin!(settled.changed());
            let closed = std::pin::pin!(sender.closed());
            let event = std::pin::pin!(fired.recv());
            match select(select(next, closed), event).await {
                Either::Left((Either::Left((Ok(()), _)), _)) => break,
                Either::Left((Either::Left((Err(_), _)), _))
                | Either::Left((Either::Right(_), _))
                | Either::Right((None, _)) => return,
                Either::Right((Some((event, reply)), _)) => {
                    let _ = reply.send(live.fire(event).await);
                }
            }
        }
    }
}

/// Run the watch detached from the request, on the service worker as a
/// local task. Demo limit: natively it is not run at all (the stream
/// stays open and empty), as the driver's watch is not known to be
/// `Send` and no native page watches a view.
fn spawn_live<F>(future: F)
where
    F: std::future::Future<Output = ()> + 'static,
{
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    wasm_bindgen_futures::spawn_local(future);
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    drop(future);
}

// Native: the worker's test state for a native run lives with the
// repository tests.
#[cfg(all(test, not(all(target_arch = "wasm32", target_os = "unknown"))))]
mod tests {
    use bytes::Bytes;
    use tonk_analyzer::notation::tour::{Cell, evaluate_on_branch, watch_cell};
    use tonk_schema::prelude::DidExt as _;

    use super::run_live;
    use crate::router::repository::profile_library_tests::test_state;
    use crate::router::repository::{
        BranchConfiguration, RepositoryConfiguration, create_repository,
    };

    const TOUR: &str = include_str!("../../../tonk-analyzer/tests/notation-tour/tour.md");
    const VIEW: &str = "(select (list/card list:home is: ?card))";

    /// The ```notation fences of the tour, in order.
    fn cells() -> Vec<String> {
        let mut out = Vec::new();
        let mut current: Option<Vec<&str>> = None;
        for line in TOUR.lines() {
            match &mut current {
                None if line.trim_start().starts_with("```notation") => current = Some(Vec::new()),
                Some(lines) if line.trim_start().starts_with("```") => {
                    out.push(lines.join("\n"));
                    current = None;
                }
                Some(lines) => lines.push(line),
                None => {}
            }
        }
        out
    }

    /// A frame's ops, as dialog-html serializes them.
    fn ops(frame: &Bytes) -> Vec<dialog_html::wire::WireOp> {
        let frame: serde_json::Value = serde_json::from_slice(frame).expect("a frame is JSON");
        serde_json::from_value(frame["ops"].clone()).unwrap_or_default()
    }

    /// The texts a frame's ops create.
    fn texts(frame: &Bytes) -> Vec<String> {
        ops(frame)
            .into_iter()
            .filter_map(|op| match op {
                dialog_html::wire::WireOp::Create {
                    node: dialog_html::HtmlNode::Text(text),
                    ..
                } => Some(text),
                _ => None,
            })
            .collect()
    }

    /// The click binding of the element a frame places the text `text`
    /// under.
    fn click_of(frame: &Bytes, text: &str) -> Option<u32> {
        use dialog_html::HtmlNode;
        use dialog_html::wire::WireOp;
        let ops = ops(frame);
        let node = ops.iter().find_map(|op| match op {
            WireOp::Create {
                id,
                node: HtmlNode::Text(written),
            } if written == text => Some(*id),
            _ => None,
        })?;
        let parent = ops.iter().find_map(|op| match op {
            WireOp::Place { id, parent, .. } if *id == node => *parent,
            _ => None,
        })?;
        ops.iter().find_map(|op| match op {
            WireOp::Create {
                id,
                node: HtmlNode::Element { events, .. },
            } if *id == parent => events
                .iter()
                .find(|event| event.kind == "click")
                .map(|event| event.binding),
            _ => None,
        })
    }

    /// The `class` a frame sets on any element.
    fn classes(frame: &Bytes) -> Vec<String> {
        use dialog_html::HtmlNode;
        use dialog_html::wire::WireOp;
        ops(frame)
            .into_iter()
            .filter_map(|op| match op {
                WireOp::Set {
                    node: HtmlNode::Element { attributes, .. },
                    ..
                } => attributes
                    .into_iter()
                    .find(|(name, _)| name == "class")
                    .and_then(|(_, value)| value),
                _ => None,
            })
            .collect()
    }

    /// The next frame, or `None` when none comes within `limit`.
    async fn next(
        receiver: &mut tokio::sync::mpsc::UnboundedReceiver<Bytes>,
        limit: web_time::Duration,
    ) -> Option<Bytes> {
        let frame = std::pin::pin!(receiver.recv());
        let late = std::pin::pin!(crate::r#async::sleep(limit));
        match futures_util::future::select(frame, late).await {
            futures_util::future::Either::Left((frame, _)) => frame,
            futures_util::future::Either::Right(_) => None,
        }
    }

    /// A watched card draws a commit as soon as the branch settles, with
    /// no tick to wait for, and two commits in quick succession are both
    /// drawn: the second is not lost to the frame the first started.
    #[dialog_common::test]
    async fn a_watched_view_draws_each_commit_as_the_branch_settles() {
        let tonk = test_state().await;
        let repository = create_repository(
            &tonk,
            "Live",
            &RepositoryConfiguration::default().branch("main", BranchConfiguration::default()),
        )
        .await
        .expect("the space creates");
        let session = tonk
            .reactor
            .repository(repository.did().repo_key())
            .branch("main")
            .acquire(&tonk.operator)
            .await
            .expect("the branch opens");
        let cells = cells();
        let at = cells
            .iter()
            .position(|cell| cell.contains(VIEW))
            .expect("the tour has a view cell");
        let context = |upto: usize| cells[..upto].to_vec();
        for (before, source) in cells[..=at].iter().enumerate() {
            let cell = Cell {
                source: source.clone(),
                context: context(before),
            };
            evaluate_on_branch(session.handle(), &cell, &tonk.operator).await;
        }
        session.poll(&tonk.operator).await;
        let view = Cell {
            source: cells[at].clone(),
            context: context(at),
        };
        let mut live = watch_cell(session.handle(), &view).expect("the card is watched");
        let (sender, mut receiver) = tokio::sync::mpsc::unbounded_channel::<Bytes>();
        let settled = session.state.settled();

        // A commit as the route makes one: the cell, then the settle.
        let write = |title: &str| Cell {
            source: format!(
                "(assert (todo todo:{} title: \"{title}\" state: :open list: list:home))",
                title.to_lowercase().replace(' ', "-")
            ),
            context: context(at + 1),
        };
        let (firing, fired) = tokio::sync::mpsc::unbounded_channel::<super::Firing>();
        let page = async {
            let first = next(&mut receiver, web_time::Duration::from_secs(10))
                .await
                .expect("the first frame");
            assert!(!texts(&first).is_empty(), "the card is drawn");

            let answer =
                evaluate_on_branch(session.handle(), &write("Fix tap"), &tonk.operator).await;
            assert!(answer.wrote, "{:?}", answer.error);
            session.poll(&tonk.operator).await;
            let settled_at = web_time::Instant::now();
            let frame = next(&mut receiver, web_time::Duration::from_secs(5))
                .await
                .expect("a frame after the commit");
            let waited = settled_at.elapsed();
            assert!(texts(&frame).contains(&"Fix tap".to_owned()), "{frame:?}");
            let tap = click_of(&frame, "Fix tap").expect("the new item binds a click");
            assert!(
                waited < web_time::Duration::from_millis(100),
                "the frame waited {waited:?} after the branch settled"
            );

            for title in ["Oil hinge", "Sand door"] {
                let answer =
                    evaluate_on_branch(session.handle(), &write(title), &tonk.operator).await;
                assert!(answer.wrote, "{:?}", answer.error);
                session.poll(&tonk.operator).await;
            }
            let mut drawn = Vec::new();
            while !drawn.contains(&"Sand door".to_owned()) {
                let frame = next(&mut receiver, web_time::Duration::from_secs(5))
                    .await
                    .unwrap_or_else(|| panic!("the second commit is drawn: {drawn:?}"));
                drawn.extend(texts(&frame));
            }
            assert!(drawn.contains(&"Oil hinge".to_owned()), "{drawn:?}");

            // A click the page fires: the loop builds the command from the
            // binding and the row as it is, commits it, and the item's
            // class comes back as a change of the same element.
            let (reply, answered) = tokio::sync::oneshot::channel::<
                Result<tonk_analyzer::notation::tour::Answer, String>,
            >();
            firing
                .send((
                    tonk_analyzer::notation::tour::Fired {
                        binding: tap,
                        data: vec![],
                    },
                    reply,
                ))
                .expect("the loop takes events");
            let answer = answered
                .await
                .expect("the loop answers")
                .expect("the click builds a command");
            assert!(answer.wrote, "{:?}", answer.error);
            let mut changed = Vec::new();
            while !changed.contains(&"done".to_owned()) {
                let frame = next(&mut receiver, web_time::Duration::from_secs(5))
                    .await
                    .unwrap_or_else(|| panic!("the click is drawn: {changed:?}"));
                changed.extend(classes(&frame));
            }
            drop(receiver);
        };
        let did = repository.did();
        let watching = super::Watching {
            live: &mut live,
            tonk: &tonk,
            session: &session,
            repo: did.repo_key(),
            branch: "main",
        };
        futures_util::future::join(run_live(watching, 1, settled, sender, fired), page).await;
    }

    /// A stand-in view: each frame is its count; building the second
    /// lands a commit on the branch, as one can land while the worker
    /// builds a frame.
    struct Landing {
        built: u64,
        branch: tokio::sync::watch::Sender<u64>,
    }

    impl super::Frames for Landing {
        async fn frame(&mut self) -> Result<Option<serde_json::Value>, String> {
            self.built += 1;
            if self.built == 2 {
                self.branch.send_modify(|count| *count += 1);
            }
            Ok(Some(serde_json::json!({ "built": self.built })))
        }

        async fn fire(
            &mut self,
            _: tonk_analyzer::notation::tour::Fired,
        ) -> Result<tonk_analyzer::notation::tour::Answer, String> {
            Err("a stand-in binds no event".into())
        }
    }

    /// A commit that lands while a frame is being built is drawn by the
    /// next frame, with no further commit to wake the loop.
    #[dialog_common::test]
    async fn a_commit_landing_while_a_frame_is_built_is_drawn_next() {
        let (branch, settled) = tokio::sync::watch::channel(0u64);
        let (sender, mut receiver) = tokio::sync::mpsc::unbounded_channel::<Bytes>();
        let landing = Landing {
            built: 0,
            branch: branch.clone(),
        };
        let built = |frame: Bytes| -> u64 {
            serde_json::from_slice::<serde_json::Value>(&frame).expect("JSON")["built"]
                .as_u64()
                .expect("a count")
        };
        let page = async {
            let limit = web_time::Duration::from_millis(500);
            let first = next(&mut receiver, limit).await.expect("the first frame");
            assert_eq!(built(first), 1);
            // A commit: the loop builds frame 2, during which another lands.
            branch.send_modify(|count| *count += 1);
            let second = next(&mut receiver, limit)
                .await
                .expect("the commit's frame");
            assert_eq!(built(second), 2);
            let third = next(&mut receiver, limit)
                .await
                .expect("the commit that landed while frame 2 was built is drawn");
            assert_eq!(built(third), 3);
            assert!(
                next(&mut receiver, web_time::Duration::from_millis(100))
                    .await
                    .is_none(),
                "nothing more moved, nothing more is drawn"
            );
            drop(receiver);
        };
        let (_firing, fired) = tokio::sync::mpsc::unbounded_channel::<super::Firing>();
        futures_util::future::join(run_live(landing, 1, settled, sender, fired), page).await;
    }
}
