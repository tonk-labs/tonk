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

use crate::reactor::{Conclusion, Query, ReactorError, Step, Waiting};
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

/// Move what an earlier release wrote on `branch`
/// ([`crate::reactor::BranchReference::migrate_once`]), and have the background
/// sync push it. A move is no commit of a route, which would say so, and a
/// space followed at its server is synced only when something says it changed:
/// it would stay as it was for everyone else until its next edit.
///
/// What came late to a branch of this release waits for the background sync
/// ([`convert_late`]): nothing a person waits for waits for that.
pub(super) async fn move_once(
    tonk: &crate::worker::TonkState,
    branch: crate::reactor::BranchReference<'_>,
) -> Result<Option<dialog_reactor::Report>, ReactorError> {
    let moved = branch.migrate_once(&tonk.operator).await?;
    if moved.is_some() {
        send(tonk, branch).await;
    }
    Ok(moved)
}

/// Have the background sync push what a move wrote on `branch`.
async fn send(tonk: &crate::worker::TonkState, branch: crate::reactor::BranchReference<'_>) {
    let repository = branch.repository;
    let key = match repository.is_profile() {
        false => Some(repository.name().to_owned()),
        true => super::account_state::require_ready_account_state(tonk)
            .await
            .ok()
            .map(|account| account.key),
    };
    if let Some(key) = key {
        tonk.sync_queue.mark_dirty(&key, super::sync::now_millis());
    }
}

/// Move what an earlier release stored on `branch` to the shape this one
/// reads and writes, the first time this worker opens the branch (see
/// [`crate::reactor::BranchReference::migrate_once`]). What moved is logged;
/// a failure is logged and returned, so a stream can tell its page, and the
/// read proceeds on what the earlier release left.
pub(super) async fn migrate_while_opening(
    tonk: &crate::worker::TonkState,
    branch: crate::reactor::BranchReference<'_>,
) -> Result<(), ReactorError> {
    match move_once(tonk, branch).await {
        Ok(moved) => {
            if let Some(moved) = moved {
                log_moved(branch.repository.name(), &moved);
            }
            Ok(())
        }
        Err(error) if is_absence(&error) => Ok(()),
        Err(error) => {
            tonk_common::log!("upgrade on '{}' failed: {error}", branch.repository.name());
            Err(error)
        }
    }
}

/// [`migrate_while_opening`] for who shows a space, and can show what is here
/// while it waits. The move is sent before this device goes on with it, all
/// of it, which takes a minute on a slow connection. So it is made by itself,
/// and after [`SENDS_QUIETLY`] this answers [`ReactorError::Sending`]. It goes
/// on, and who waits is woken when it ends ([`BranchState::move_ended`]).
///
/// The profile is waited for: what the hub does writes to it.
///
/// [`BranchState::move_ended`]: crate::reactor::BranchState::move_ended
pub(super) async fn migrate_to_show(
    tonk: &crate::worker::TonkState,
    target: &QueryTarget,
) -> Result<(), ReactorError> {
    let branch = target.branch(tonk);
    let pending = branch.migration_pending(&tonk.operator).await;
    if matches!(target, QueryTarget::Profile { .. }) || !matches!(pending, Ok(true)) {
        return migrate_while_opening(tonk, branch).await;
    }
    let state = branch.acquire(&tonk.operator).await?.state;
    if state.is_migrating() && state.waiting() == Some(Waiting::Sending) {
        return Err(ReactorError::Sending);
    }
    let (ends, mut ended) = tokio::sync::oneshot::channel();
    let (tonk, target) = (tonk.clone(), target.clone());
    spawn_detached(async move {
        let _ = ends.send(migrate_while_opening(&tonk, target.branch(&tonk)).await);
    });
    loop {
        tokio::select! {
            biased;
            moved = &mut ended => {
                return moved.unwrap_or_else(|_| {
                    let reason = "the move ended without an answer".to_owned();
                    Err(ReactorError::Upgrade { reason })
                });
            }
            _ = crate::sleep(SENDS_QUIETLY) => {
                if state.sends_slowly() {
                    return Err(ReactorError::Sending);
                }
            }
        }
    }
}

/// Say what became of what an earlier release wrote in the space `name`.
fn log_moved(name: &str, moved: &dialog_reactor::Report) {
    let rules = &moved.migrated.rules;
    let converted = moved.entries.iter().filter(|entry| entry.became.is_ok());
    tonk_common::log!(
        "moved '{name}' to this release: {} of its own definitions converted, \
         {} rule(s) installed again",
        converted.count(),
        rules.reinstalled.len()
    );
    for entry in &moved.entries {
        if let Err(kept) = &entry.became {
            tonk_common::log!("{:?} on '{name}' is kept as it was: {kept:?}", entry.of);
        }
    }
    for (rule, reasons) in &rules.unmapped {
        tonk_common::log!(
            "rule {rule} on '{name}' answers nothing until it is written again: \
             {reasons:?}"
        );
    }
    for rule in &rules.undecodable {
        tonk_common::log!("rule {rule} on '{name}' does not read and answers nothing");
    }
}

/// Convert what an earlier release wrote and something brought late to the
/// branches that are open ([`convert_late_on`]). The background sync runs it,
/// so nothing a person waits for waits for it.
pub(super) async fn convert_late(tonk: &crate::worker::TonkState) {
    for (repo, name) in tonk.reactor.unlooked() {
        convert_late_on(tonk, tonk.reactor.repository(&repo).branch(&name)).await;
    }
}

/// Have what was converted on `branch` pushed, and shown on the pages that are
/// open.
pub(super) async fn send_and_show(
    tonk: &crate::worker::TonkState,
    branch: crate::reactor::BranchReference<'_>,
) {
    send(tonk, branch).await;
    tonk.reactor.run_scheduled_polls(&tonk.operator).await;
}

/// Convert what came late to `branch`
/// ([`crate::reactor::BranchReference::convert_late`]), say what became of it,
/// and have it pushed and shown. A failure is only logged.
pub(super) async fn convert_late_on(
    tonk: &crate::worker::TonkState,
    branch: crate::reactor::BranchReference<'_>,
) {
    let late = branch.convert_late(&tonk.operator).await;
    show_late(tonk, branch, late).await;
}

/// [`convert_late_on`] for what was just imported to `branch`, which no other
/// device has ([`crate::reactor::BranchReference::convert_imported`]).
pub(super) async fn convert_imported(
    tonk: &crate::worker::TonkState,
    branch: crate::reactor::BranchReference<'_>,
) {
    let late = branch.convert_imported(&tonk.operator).await;
    show_late(tonk, branch, late).await;
}

async fn show_late(
    tonk: &crate::worker::TonkState,
    branch: crate::reactor::BranchReference<'_>,
    late: Result<Option<dialog_reactor::Report>, ReactorError>,
) {
    let name = branch.repository.name();
    match late {
        Ok(Some(moved)) => {
            log_moved(name, &moved);
            send_and_show(tonk, branch).await;
        }
        Ok(None) => {}
        Err(ReactorError::Paused) => {
            super::sync::publish_paused_status(tonk, name, branch.name).await;
        }
        Err(error) => {
            tonk_common::log!("what came late to '{name}' was not looked at: {error}");
        }
    }
}

/// The control frame a stream opens with while its branch is being moved
/// to this release's storage format. The host hands it to the page as a
/// notice; the rows follow when the move is done.
pub(super) const UPGRADING_FRAME: &[u8] = br#"{"control":"upgrading"}"#;

/// The control frame a stream gets when that move waits for the server
/// ([`ReactorError::Waits`]): the device is offline, or the server doesn't
/// answer. Nothing was written. It is tried again until it is made, and the
/// rows follow then.
const WAITING_FRAME: &[u8] = br#"{"control":"waits-for-connection"}"#;

/// The same where the server is there and is being sent the move, which takes
/// long on a slow connection ([`SENDS_QUIETLY`]). What is here can be read
/// meanwhile, and nothing has to be done: the rows follow when it was sent.
const SENDING_FRAME: &[u8] = br#"{"control":"finishes-update"}"#;

/// How long a page waits for a move before it is shown what is here instead.
const SENDS_QUIETLY: web_time::Duration = web_time::Duration::from_secs(4);

/// The same where the server was reached, or need not be asked, and there is
/// no proof that this device may read the space: the person may have to sign
/// in, or the proof has still to come, or the access was taken.
const REFUSED_FRAME: &[u8] = br#"{"control":"waits-for-access"}"#;

/// The same where the person paused the space: the move has to be sent, so
/// they are asked ([`choose_move`]).
const PAUSED_FRAME: &[u8] = br#"{"control":"waits-to-send"}"#;

/// The frame a stream sends while all of a space that waits is fetched, so that
/// what is here can be shown. What it waits for is said after that.
const FETCHING_FRAME: &[u8] = br#"{"control":"fetches-to-read"}"#;

/// How long that may take before it is said.
const FETCHING_QUIETLY: web_time::Duration = web_time::Duration::from_secs(1);

/// The frame a stream sends when its branch was written by an earlier release
/// and its person has not asked for the move
/// ([`ReactorError::Held`], [`dialog_reactor::trial`]). Nothing was written. It
/// names a branch to read from once they chose to go on so ([`Choice::Read`]).
const HELD_FRAME: &[u8] = br#"{"control":"earlier-release"}"#;

/// The same where its person may only read the space: somebody else has to ask.
/// What others change meanwhile is shown, in a branch of its own each time.
const WRITER_FRAME: &[u8] = br#"{"control":"waits-for-writer"}"#;

/// The frame a stream sends when its branch can't be moved because a newer
/// version of tonk moved what its server holds
/// ([`ReactorError::NewerFormat`]). Nothing was written, and only an update
/// helps, which the page is told as well ([`super::navigate::notify_outdated`]).
const OUTDATED_FRAME: &[u8] = br#"{"control":"update-needed"}"#;

/// How long after a try that did not reach the server the next one is made:
/// the first time, and at most. Each doubles the one before.
const RETRY_FIRST: web_time::Duration = web_time::Duration::from_secs(2);
const RETRY_LAST: web_time::Duration = web_time::Duration::from_secs(30);

/// The frame a subscription opens with when its branch is not here yet (a
/// space still joining or syncing in, a repository not mounted after a
/// restart). It is not an answer: the rows follow when the branch arrives.
/// An empty set would say "nothing matched", and a page already showing
/// rows would delete them, then insert them again when the branch comes.
pub(super) const PENDING_FRAME: &[u8] = br#"{"control":"pending"}"#;

/// Where a query's branch lives, by name, so a stream that outlives the
/// request that opened it finds the branch again.
#[derive(Clone, PartialEq)]
pub(super) enum QueryTarget {
    /// A space, by repository name.
    Space { repo: String, branch: String },
    /// The profile's own repository.
    Profile { branch: String },
}

impl QueryTarget {
    /// Where the branch at `path` lives: a repository named by the profile's
    /// key is the profile's own.
    pub(super) async fn of(state: &AppState, path: QueryPath) -> QueryTarget {
        let QueryPath { repo, branch } = path;
        match super::names_profile(state, &repo).await {
            true => QueryTarget::Profile { branch },
            false => QueryTarget::Space { repo, branch },
        }
    }

    pub(super) fn branch<'a>(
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
pub(super) fn spawn_detached<F>(future: F)
where
    F: std::future::Future<Output = ()> + dialog_common::ConditionalSend + 'static,
{
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    wasm_bindgen_futures::spawn_local(future);
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    drop(tokio::spawn(future));
}

/// Move the branch at `target`, and where the server has to be reached first
/// and isn't, say so on `page` and try again until it is, or until the page is
/// gone. No guard on the state is held between two tries.
///
/// Every stream of a page asks, so one at a time tries and the others wait for
/// it. A page that opens meanwhile does not wait the time out: it wakes the
/// one that tries, so opening the space again tries at once.
pub(super) async fn move_when_reached(
    state: &AppState,
    target: &QueryTarget,
    page: &tokio::sync::mpsc::UnboundedSender<Bytes>,
) -> Result<(), ReactorError> {
    let mut told: Option<(Waiting, Option<String>)> = None;
    let mut waited = false;
    let mut pause = RETRY_FIRST;
    loop {
        let opened = {
            let tonk = state.read().await;
            let branch = target.branch(&tonk);
            branch.acquire(&tonk.operator).await
        };
        let branch = match opened {
            Ok(session) => session.state,
            Err(error) if is_absence(&error) => return Ok(()),
            Err(error) => return Err(error),
        };
        branch.hurry();
        let mut steps = branch.steps();
        // Whoever tries keeps its turn while it waits, for a person maybe, so
        // those behind it are told what it met, as it is.
        let _trying = loop {
            let refused = branch.refused();
            // While it is moved, the steps are said, not what it waited for.
            let runs = steps.borrow().is_some();
            if let Some(waits) = branch.waiting().filter(|_| !runs) {
                tell(state, target, waits, &mut told, page).await;
                waited = true;
            }
            // Who fails and leaves gives the turn away with it. What it met is
            // said before the next try, which can take long to say the same.
            tokio::select! {
                biased;
                _ = page.closed() => return Ok(()),
                _ = refused => {}
                Ok(()) = steps.changed() => say_step(&mut steps, &mut told, page),
                trying = branch.trying() => break trying,
            }
        };
        let tonk = state.read().await.clone();
        let asks = is_account(&tonk, target)
            && super::account_state::asks_for_account(&tonk, &branch.branch);
        let moved = if asks {
            branch.ask_person();
            Ok(())
        } else {
            branch.retry_migration();
            let mut moving = std::pin::pin!(async {
                // An account that is taken in is moved with that.
                if is_account(&tonk, target) {
                    tonk.profile_hydration.settled().await;
                }
                migrate_to_show(&tonk, target).await
            });
            loop {
                tokio::select! {
                    biased;
                    moved = &mut moving => break moved,
                    Ok(()) = steps.changed() => say_step(&mut steps, &mut told, page),
                }
            }
        };
        let waits = match &moved {
            Err(error) => Waiting::of(error),
            Ok(()) => asks.then_some(Waiting::Person),
        };
        let Some(waits) = waits else {
            if let (Ok(()), true, QueryTarget::Space { repo, .. }) = (&moved, waited, target) {
                let tonk = state.read().await;
                super::session::stamp_waiting_sites(&tonk, repo).await;
            }
            return moved;
        };
        let first = told.as_ref().map(|(waits, _)| *waits) != Some(waits);
        let ended = branch.move_ended();
        tell(state, target, waits, &mut told, page).await;
        waited = true;
        if first && let (Waiting::Update(_), QueryTarget::Space { repo, .. }) = (waits, target) {
            super::navigate::notify_outdated(Some(repo), false);
        }
        if waits == Waiting::Sending {
            // It goes on by itself, so nothing is tried before it ends.
            if branch.is_migrating() {
                tokio::select! {
                    _ = ended => {}
                    _ = page.closed() => return Ok(()),
                }
            }
            continue;
        }
        // Nothing passes that waits for its person, but another device may have
        // moved the space meanwhile. That is asked now and then.
        if waits == Waiting::Person {
            pause = RETRY_LAST;
        }
        let mut paused = std::pin::pin!(crate::sleep(spread(pause)));
        loop {
            tokio::select! {
                biased;
                _ = branch.hurried() => {
                    pause = RETRY_FIRST;
                    break;
                }
                // The person has asked for it, and it is being made.
                Ok(()) = steps.changed() => say_step(&mut steps, &mut told, page),
                _ = &mut paused, if waits.passes() || waits == Waiting::Person => break,
                _ = page.closed() => return Ok(()),
            }
        }
        pause = (pause * 2).min(RETRY_LAST);
    }
}

/// Whether the branch at `target` has still to be moved, or the account it
/// follows has to be and waits for its person.
pub(super) async fn waits_to_move(
    tonk: &crate::worker::TonkState,
    target: &QueryTarget,
) -> Result<bool, ReactorError> {
    let branch = target.branch(tonk);
    // A branch that nobody watched for a while is opened anew, and knows
    // nothing of its account then.
    if is_account(tonk, target) {
        let session = branch.acquire(&tonk.operator).await?;
        if super::account_state::asks_for_account(tonk, session.handle()) {
            return Ok(true);
        }
    }
    branch.migration_pending(&tonk.operator).await
}

/// Whether `target` is what the account is taken in to.
fn is_account(tonk: &crate::worker::TonkState, target: &QueryTarget) -> bool {
    matches!(target, QueryTarget::Profile { branch } if *branch == tonk.active_branch)
}

/// Say on `page` which step the move has come to. What it was `told` before is
/// said again if the move comes to wait after that.
fn say_step(
    steps: &mut tokio::sync::watch::Receiver<Option<Step>>,
    told: &mut Option<(Waiting, Option<String>)>,
    page: &tokio::sync::mpsc::UnboundedSender<Bytes>,
) {
    let Some(step) = *steps.borrow_and_update() else {
        return;
    };
    // Every try begins with that one. Where the server was out of reach, what
    // is shown meanwhile stays until it has answered.
    let begins = step == Step::Fetching;
    if begins && matches!(told, Some((waits, _)) if *waits != Waiting::Person) {
        return;
    }
    *told = None;
    let step = match step {
        Step::Fetching => "fetching",
        Step::Converting => "converting",
        Step::Sending => "sending",
    };
    let frame = serde_json::json!({ "control": "upgrading", "step": step });
    let _ = page.send(Bytes::from(frame.to_string()));
}

/// What `branch` waits for as far as its person is concerned. Who may not
/// change a space isn't asked whether to move it, and is told that.
async fn waits_to_say(
    tonk: &crate::worker::TonkState,
    branch: &dialog_repository::Branch,
    waits: Waiting,
) -> Waiting {
    let asks = waits == Waiting::Person && tonk_account::peer::upstream(branch).is_some();
    let space = branch.of();
    if asks
        && super::public_access::can_read(tonk, space).await
        && !super::public_access::can(tonk, space, "/use/put").await
    {
        return Waiting::Writer;
    }
    waits
}

/// Say on `page` what its branch waits for, and which branch shows what is
/// here meanwhile, unless it was `told` that already.
async fn tell(
    state: &AppState,
    target: &QueryTarget,
    waits: Waiting,
    told: &mut Option<(Waiting, Option<String>)>,
    page: &tokio::sync::mpsc::UnboundedSender<Bytes>,
) {
    let (waits, chosen, asked) = {
        let tonk = state.read().await.clone();
        match target.branch(&tonk).acquire(&tonk.operator).await {
            Ok(session) => {
                let branch = session.handle();
                let waits = waits_to_say(&tonk, branch, waits).await;
                let asked = super::library::is_converted(branch);
                (waits, super::library::is_only_read(branch), asked)
            }
            Err(_) => (waits, false, false),
        }
    };
    // A try from before the person asked can end after. The question is not put
    // again then: the move they asked for says its steps.
    if asked && waits == Waiting::Person && matches!(target, QueryTarget::Space { .. }) {
        return;
    }
    let shows = match waits {
        Waiting::Server | Waiting::Sending | Waiting::Proof | Waiting::Paused | Waiting::Writer => {
            true
        }
        Waiting::Person => chosen,
        Waiting::Update(_) => false,
    };
    let reads = match target {
        _ if shows => {
            let tonk = state.read().await.clone();
            let aside = target.branch(&tonk);
            let mut aside = std::pin::pin!(aside.read_aside(&tonk.operator));
            let aside = tokio::select! {
                biased;
                aside = &mut aside => aside,
                _ = crate::sleep(FETCHING_QUIETLY) => {
                    // From a server out of reach nothing is fetched. Another
                    // page's try can hold this one up.
                    if told.is_none() {
                        let _ = page.send(Bytes::from_static(match waits {
                            Waiting::Server => WAITING_FRAME,
                            Waiting::Sending => SENDING_FRAME,
                            _ => FETCHING_FRAME,
                        }));
                    }
                    aside.await
                }
            };
            let aside = aside.unwrap_or_else(|error| {
                tonk_common::log!("what is here is not shown while it waits: {error}");
                None
            });
            // Whether someone is signed in is said in the session of a branch,
            // which the one to read from does not share.
            let named = told.as_ref().and_then(|(_, reads)| reads.as_ref());
            if let (QueryTarget::Profile { .. }, Some(aside)) = (target, &aside)
                && named != Some(aside)
            {
                super::account::publish_link_on(&tonk, aside).await;
            }
            aside
        }
        _ => None,
    };
    let says = Some((waits, reads));
    if *told == says {
        return;
    }
    *told = says;
    let reads = told.as_ref().and_then(|(_, reads)| reads.as_deref());
    let _ = page.send(match reads {
        None => Bytes::from_static(waiting_frame(waits)),
        Some(reads) => {
            let frame = serde_json::from_slice(waiting_frame(waits));
            let mut frame: serde_json::Value = frame.expect("a frame is JSON");
            frame["reads"] = reads.into();
            Bytes::from(frame.to_string())
        }
    });
}

/// `pause`, or up to half of it more or less. Many devices wait for a server
/// that was down, and each would refuse the others' moves if they all came
/// back in the same second.
fn spread(pause: web_time::Duration) -> web_time::Duration {
    pause.mul_f64(0.5 + rand::random::<f64>())
}

/// What a stream says while its branch waits to be moved.
fn waiting_frame(waits: Waiting) -> &'static [u8] {
    match waits {
        Waiting::Server => WAITING_FRAME,
        Waiting::Sending => SENDING_FRAME,
        Waiting::Proof => REFUSED_FRAME,
        Waiting::Paused => PAUSED_FRAME,
        Waiting::Person => HELD_FRAME,
        Waiting::Writer => WRITER_FRAME,
        Waiting::Update(_) => OUTDATED_FRAME,
    }
}

/// What a person chose for a space that waits to be moved.
#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum Choice {
    /// To convert it at all ([`dialog_reactor::trial`]).
    Convert,
    /// To send the move though the space is paused. It stays paused.
    Send,
    /// To leave the space as it is, and only read it.
    Read,
}

/// `POST /api/repository/{repo}/branch/{branch}/move/{choice}`: a person chose
/// how the branch is moved. The streams that wait for the move go on with it.
///
/// Only tonk's own page in a browser may ask ([`super::OwnPage`]): whoever else
/// does is refused, however the request got here. A space's page whose request
/// tonk's page relays is refused there (`tonk-portal`). A program that is no
/// browser is told by the variable it is started with.
#[wasm_compat]
pub(crate) async fn choose_move(
    State(state): State<AppState>,
    Path((repo, branch, choice)): Path<(String, String, Choice)>,
    own: Option<axum::Extension<super::OwnPage>>,
) -> Result<StatusCode, TonkWorkerError> {
    if own.is_none() {
        let refused = "only tonk's own page may have a space moved";
        return Err(TonkWorkerError::Forbidden(refused.to_owned()));
    }
    let target = match super::names_profile(&state, &repo).await {
        true => QueryTarget::Profile { branch },
        false => QueryTarget::Space { repo, branch },
    };
    let tonk = state.read().await;
    let branch = target.branch(&tonk);
    let session = branch.acquire(&tonk.operator).await;
    let session = session.map_err(reactor_to_error)?;
    if matches!(choice, Choice::Convert)
        && is_account(&tonk, &target)
        && super::account_state::asks_for_account(&tonk, session.handle())
    {
        let taken = super::account_state::take_asked_account(&tonk, session.handle()).await;
        session.state.hurry();
        return taken.map(|()| StatusCode::NO_CONTENT);
    }
    match choice {
        Choice::Convert => super::library::convert(session.handle()),
        Choice::Send => session.state.send_paused(),
        Choice::Read => {
            let aside = branch.read_aside(&tonk.operator).await;
            aside.map_err(reactor_to_error)?;
            super::library::only_read(session.handle());
            session.state.hurry();
            return Ok(StatusCode::NO_CONTENT);
        }
    }
    session.state.retry_migration();
    let moved = move_once(&tonk, branch).await;
    // Whether it was made or waits for something else now, who waits is told.
    session.state.hurry();
    moved.map_err(reactor_to_error)?;
    Ok(StatusCode::NO_CONTENT)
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
/// opens, on what the earlier release left. One that waits for the server
/// sends [`WAITING_FRAME`] and is made as soon as the server answers.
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
        if let Err(error) = move_when_reached(&state, &target, &sender).await {
            let failed = serde_json::json!({
                "control": "upgrade-failed",
                "reason": error.to_string(),
            });
            let _ = sender.send(Bytes::from(failed.to_string()));
        }
        if sender.is_closed() {
            return;
        }
        // The guard is held for the subscribe only: the frames are
        // forwarded below without it, as a stream the request returned
        // directly would be.
        let subscribed = {
            let tonk = state.read().await;
            let branch = target.branch(&tonk);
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
        if waits_to_move(tonk, &target).await.unwrap_or(false) {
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
        // A space a newer version of tonk moved before its content got here:
        // "nothing matched" would read as an empty space.
        if wire.is_empty()
            && let QueryTarget::Space { repo, branch } = &target
            && tonk.sync_queue.is_held(repo, branch)
            && !super::repository::has_arrived(tonk, repo).await
        {
            return Err(super::sync::newer_format_here(repo));
        }
        Ok(Json(wire).into_response())
    }
}

/// Tell a query consumer to hold its reconnect for `controllerchange`, then
/// close immediately so this response cannot pin the retiring worker.
pub(super) fn retry_later(conclusions: Option<Vec<Conclusion>>) -> Response {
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
        ReactorError::NewerFormat { repo, .. } => super::sync::newer_format_here(&repo),
        ReactorError::QueryFailed(_)
        | ReactorError::Commit(_)
        | ReactorError::Pull(_)
        | ReactorError::Download(_)
        | ReactorError::UnreadableHead { .. }
        | ReactorError::Push(_)
        | ReactorError::Upgrade { .. } => TonkWorkerError::Internal(err.to_string()),
        ReactorError::Held { .. }
        | ReactorError::Paused
        | ReactorError::ReadOnly
        | ReactorError::Kept { .. } => held(&err),
        ReactorError::Waits { .. } => waits_for_connection(),
        ReactorError::Sending => finishes_update(),
    }
}

/// What a request that needs a move not made yet is answered: the server has
/// to be reached once first ([`ReactorError::Waits`]).
pub(super) fn waits_for_connection() -> TonkWorkerError {
    TonkWorkerError::Upstream {
        status: 503,
        code: Some("WAITS_FOR_CONNECTION".to_string()),
        message: "this space has to connect once to finish an update; it is saved after that"
            .to_string(),
    }
}

/// What a request that needs a move is answered while that is being sent
/// ([`ReactorError::Sending`]).
pub(super) fn finishes_update() -> TonkWorkerError {
    TonkWorkerError::Upstream {
        status: 503,
        code: Some("FINISHES_UPDATE".to_string()),
        message: "this space is finishing an update; it can be changed after that".to_string(),
    }
}

/// What a request is answered that needs a move its person has not agreed to,
/// or writes to what is there to be read only.
pub(super) fn held(error: &ReactorError) -> TonkWorkerError {
    TonkWorkerError::Upstream {
        status: 409,
        code: Some(
            match error {
                ReactorError::Paused => "WAITS_TO_SEND",
                ReactorError::ReadOnly | ReactorError::Kept { .. } => "READ_ONLY",
                _ => "EARLIER_RELEASE",
            }
            .to_string(),
        ),
        message: error.to_string(),
    }
}

/// Frame a stream of frames as an SSE response.
///
/// Shared by the ordinary subscribe path and the waiting-room path so a
/// pending subscription is indistinguishable on the wire from a live
/// one — same content type, same framing, same open stream. The stream
/// owns the subscriber it reads, so the response body's end, when the
/// page closes it, drops the subscriber and its dialog reader.
pub(super) fn sse_response(
    frames: impl futures_util::Stream<Item = Bytes> + Send + 'static,
) -> Response {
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
pub(super) fn is_absence(err: &ReactorError) -> bool {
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
                // It is here and has rows: "nothing matched" would say they
                // are gone.
                ReactorError::NewerFormat { .. } => false,
                ReactorError::QueryFailed(_)
                | ReactorError::Commit(_)
                | ReactorError::Pull(_)
                | ReactorError::Download(_)
                | ReactorError::UnreadableHead { .. }
                | ReactorError::Push(_)
                | ReactorError::Waits { .. }
                | ReactorError::Sending
                | ReactorError::Paused
                | ReactorError::ReadOnly
                | ReactorError::Kept { .. }
                | ReactorError::Held { .. }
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

        let newer = ReactorError::NewerFormat {
            repo: "did:key:zMoved".into(),
            branch: "main".into(),
            source: dialog_repository::ResolveError::NewerFormat {
                level: 1,
                reads_up_to: 0,
            },
        };
        assert_eq!(is_absence(&newer), absent(&newer));
        assert!(matches!(
            reactor_to_error(newer),
            TonkWorkerError::Upstream { code: Some(code), .. }
                if code == super::super::sync::NEWER_FORMAT
        ));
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

    /// A definition of an earlier release that lies in a branch of this one
    /// keeps nobody waiting: the branch opens at once, and what became of the
    /// definition is recorded by the next background sync.
    ///
    /// Native only, as its fixture is. The worker in a browser runs the same
    /// code.
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    #[dialog_common::test]
    async fn an_opening_leaves_what_came_late_to_the_next_sync() {
        use dialog_corpus::{Cardinality, Fact, Relation, Selector, Statement, Update, Value};
        use futures_util::TryStreamExt as _;

        struct Raw(Fact);
        impl Statement for Raw {
            fn assert(self, update: &mut impl Update) {
                update.associate(self.0.the, self.0.of, self.0.is, Cardinality::One);
            }
            fn retract(self, update: &mut impl Update) {
                update.dissociate(self.0.the, self.0.of, self.0.is);
            }
        }

        let state = crate::router::command::tests::native::test_state().await;
        let tonk = state.read().await;
        let branch = tonk.reactor.profile_repository().branch("late");
        let session = branch.acquire(&tonk.operator).await.expect("it opens");
        let handle = session.handle().clone();
        let mut brought = handle.transaction();
        for (the, is) in [
            (
                "db.attribute/id",
                Value::String("xyz.late.plant/name".into()),
            ),
            (
                "db.attribute/as",
                Value::Entity("text:".parse().expect("an address")),
            ),
            (
                "db.attribute/pick",
                Value::Entity("last:".parse().expect("an address")),
            ),
        ] {
            brought = brought.assert(Raw(Fact {
                the: the.parse().expect("a relation"),
                of: "the:7cVfgArCheMR6Cs4t6vz5rfnqd56vZq4ndaBrY5xkxXy"
                    .parse()
                    .expect("an address"),
                is,
            }));
        }
        let brought = brought.commit().perform(&tonk.operator).await;
        let published = brought.expect("it commits").publish();
        published.perform(&tonk.operator).await.expect("it lands");

        let kept = async || {
            handle.refresh(&tonk.operator).await.expect("it refreshes");
            let kept: Relation = "xyz.tonk.migration/kept".parse().expect("a relation");
            let kept = handle.claims().select(Selector::new().the(kept)).to_owned();
            let kept = kept.perform(&tonk.operator).await.expect("it reads");
            let kept: Vec<Fact> = kept.try_collect().await.expect("it reads");
            kept.len()
        };
        migrate_while_opening(&tonk, branch)
            .await
            .expect("the branch opens");
        assert_eq!(kept().await, 0, "the opening waited for what came late");
        crate::router::drain_sync(&state).await;
        assert_eq!(kept().await, 1);
    }

    /// An import converts what came late to its own branch and waits for no
    /// other, whose definitions may have to come from a server.
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    #[dialog_common::test]
    async fn an_import_looks_through_no_other_space() {
        use axum::extract::{Path, State};
        use dialog_corpus::{Cardinality, Fact, Statement, Update, Value};

        struct Raw(Fact);
        impl Statement for Raw {
            fn assert(self, update: &mut impl Update) {
                update.associate(self.0.the, self.0.of, self.0.is, Cardinality::One);
            }
            fn retract(self, update: &mut impl Update) {
                update.dissociate(self.0.the, self.0.of, self.0.is);
            }
        }

        let state = crate::router::command::tests::native::test_state().await;
        let made = crate::router::repository::put_repository(
            State(state.clone()),
            Path("target".to_owned()),
            axum::http::HeaderMap::new(),
            axum::body::Bytes::from("{}"),
        );
        let (_, made) = made.await.expect("a space");
        let repo = made.0.name.clone();
        {
            let tonk = state.read().await;
            let branch = tonk.reactor.profile_repository().branch("late");
            let session = branch.acquire(&tonk.operator).await.expect("it opens");
            let handle = session.handle().clone();
            let mut brought = handle.transaction();
            for (the, is) in [
                (
                    "db.attribute/id",
                    Value::String("xyz.late.plant/name".into()),
                ),
                ("db.attribute/as", Value::Entity("text:".parse().unwrap())),
                ("db.attribute/pick", Value::Entity("last:".parse().unwrap())),
            ] {
                brought = brought.assert(Raw(Fact {
                    the: the.parse().unwrap(),
                    of: "the:7cVfgArCheMR6Cs4t6vz5rfnqd56vZq4ndaBrY5xkxXy"
                        .parse()
                        .unwrap(),
                    is,
                }));
            }
            let brought = brought.commit().perform(&tonk.operator).await;
            brought
                .unwrap()
                .publish()
                .perform(&tonk.operator)
                .await
                .unwrap();
        }
        let waiting = async || {
            let tonk = state.read().await;
            tonk.reactor
                .unlooked()
                .iter()
                .any(|(_, branch)| branch == "late")
        };
        assert!(waiting().await);
        let path = crate::router::evaluate::EvaluatePath {
            repo,
            branch: "main".to_owned(),
        };
        let csv = "the,of,as,is,cause\nxyz.pets.pet/name,pet:rex,text,Rex,\n";
        let taken = crate::router::transfer::import(State(state.clone()), Path(path), csv.into());
        let _ = taken.await.expect("it is taken");
        assert!(waiting().await, "the import looked through another branch");
    }

    /// A space that this device has no access to says so and names the branch
    /// that shows what is here. A page reads that as any branch and can write
    /// nothing to it.
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    #[dialog_common::test]
    async fn it_names_a_branch_to_read_while_a_space_waits() {
        use crate::router::transact::tests::space_of_an_earlier_release;

        let state = crate::router::command::tests::native::test_state().await;
        let space = space_of_an_earlier_release(&state).await;
        let repo = space.to_string();
        crate::router::library::convert_space(&space);
        crate::router::transact::tests::serve_out_of_reach(&state, &space, "main").await;
        let target = QueryTarget::Space {
            repo: repo.clone(),
            branch: "main".to_owned(),
        };
        let (page, mut frames) = tokio::sync::mpsc::unbounded_channel();
        let waits = {
            let state = state.clone();
            let target = target.clone();
            tokio::spawn(async move { move_when_reached(&state, &target, &page).await })
        };
        let mut said = serde_json::Value::Null;
        // It may take long enough for the page to be told that it is fetched.
        while said.is_null() || said["control"] == "fetches-to-read" || said["step"].is_string() {
            let frame = frames.recv().await.expect("it says what it waits for");
            said = serde_json::from_slice(&frame).expect("a frame is JSON");
        }
        assert_eq!(said["control"], "waits-for-access");
        let aside = said["reads"]
            .as_str()
            .expect("it names a branch")
            .to_owned();
        drop(frames);
        waits.await.expect("it ends").expect("the page is gone");

        // Its page opens there: which one it is stands in the session, and the
        // branch is as it was.
        let head = async || {
            let tonk = state.read().await;
            let branch = tonk.reactor.repository(&repo).branch(&aside);
            let session = branch.acquire(&tonk.operator).await.expect("it opens");
            session.handle().revision()
        };
        let before = head().await;
        let at = format!("{repo}/branch/{aside}");
        let load = serde_json::json!({ "invoke": {
            "command": ":tonk/load", "record": { "path": "/" }, "this": "site:reader"
        } });
        let (status, answer) = crate::router::transact::tests::transact(&state, &at, load).await;
        assert_eq!(status, axum::http::StatusCode::OK, "{answer}");
        let (app, _lsp) = crate::api_router_from_state(state.clone());
        assert_eq!(
            crate::router::branch::tests::site_field(&app, &at, "site:reader", "path").await,
            Some("/".to_owned())
        );
        assert_eq!(head().await, before, "nothing was committed");
        let tonk = state.read().await;
        let aside = tonk.reactor.repository(&repo).branch(&aside);
        assert!(
            !aside
                .migration_pending(&tonk.operator)
                .await
                .expect("it opens")
        );
        let text = "(concept :test/note :the test.note/text :as text)";
        for expected_revision in [None, Some(None)] {
            let query = crate::router::evaluate::EvaluateQuery {
                transact: true,
                preview: false,
                confirmed: false,
                expected_revision,
            };
            let body = Bytes::from_static(text.as_bytes());
            let written =
                crate::router::evaluate::evaluate_on_branch(&tonk, aside, None, body, query).await;
            let refused = written.map(drop).expect_err("it is there to be read only");
            assert!(
                matches!(&refused, TonkWorkerError::Upstream { code: Some(code), .. }
                    if code == "READ_ONLY"),
                "{refused:?}"
            );
        }
    }

    /// A move that its server takes long over is not waited for: the page is
    /// told, and named the branch that shows what is here, while the move goes
    /// on. What comes of it is said after that.
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    #[dialog_common::test]
    async fn it_names_a_branch_to_read_while_the_move_is_sent() {
        use crate::router::transact::tests::{own_space_of_an_earlier_release, serve_at};

        // It lets everyone in and answers nobody, until it is shut.
        let server = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}", server.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let mut held = Vec::new();
            while let Ok((asked, _)) = server.accept().await {
                held.push(asked);
            }
        });
        let state = crate::router::command::tests::native::test_state().await;
        let space = own_space_of_an_earlier_release(&state).await;
        crate::router::library::convert_space(&space);
        serve_at(&state, &space, "main", &endpoint).await;
        let target = QueryTarget::Space {
            repo: space.to_string(),
            branch: "main".to_owned(),
        };
        let (page, mut frames) = tokio::sync::mpsc::unbounded_channel();
        let waits = {
            let state = state.clone();
            let target = target.clone();
            tokio::spawn(async move { move_when_reached(&state, &target, &page).await })
        };
        let mut said = async |before: &str| loop {
            let frame = frames.recv().await.expect("it says what it waits for");
            let said: serde_json::Value = serde_json::from_slice(&frame).expect("it is JSON");
            if said["control"] != before && said["reads"].is_string() {
                return said;
            }
        };
        let first = said("").await;
        assert_eq!(first["control"], "finishes-update");
        // Who comes now is told at once, and nothing else is tried.
        {
            let tonk = state.read().await;
            let asked = web_time::Instant::now();
            let told = migrate_to_show(&tonk, &target).await;
            assert!(matches!(told, Err(ReactorError::Sending)), "{told:?}");
            assert!(asked.elapsed() < SENDS_QUIETLY);
        }
        server.abort();
        let then = said("finishes-update").await;
        assert_eq!(then["control"], "waits-for-connection");
        assert_eq!(then["reads"], first["reads"], "the same is shown");
        drop(frames);
        waits.await.expect("it ends").expect("the page is gone");
    }

    /// An account whose server is out of reach is read from a branch beside
    /// it as well. That one says who is signed in, a page of the account opens
    /// there as one of the profile's, and nothing is written to either.
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    #[dialog_common::test]
    async fn it_names_a_branch_to_read_while_the_account_waits() {
        use crate::router::transact::tests::{serve_out_of_reach, transact};
        use dialog_query::{Output as _, Query, Term};
        use tonk_schema::AccountLink;

        let state = crate::router::command::tests::native::test_state().await;
        let (profile, active) = {
            let tonk = state.read().await;
            (tonk.profile.did(), tonk.active_branch.clone())
        };
        {
            let tonk = state.read().await;
            let root = dialog_credentials::Ed25519Signer::generate().await;
            let grant = tonk_identity::delegation::mint_device_delegation(root.unwrap(), &profile);
            let root = tonk_worker_api::SaveRootRequest {
                credential_id: "test".to_owned(),
                delegation_hex: hex::encode(grant.await.unwrap().to_bytes().unwrap()),
                passkey: None,
                encryption_key: None,
            };
            let kept = crate::router::identity::persist_root(&tonk, root).await;
            kept.expect("the account's grant is kept");
            let attached = crate::router::account::attach_test_account(&tonk).await;
            attached.expect("somebody is signed in");
        }
        serve_out_of_reach(&state, &profile, &active).await;
        {
            let tonk = state.read().await;
            let main = tonk.reactor.profile_repository().branch(&active);
            let session = main.acquire(&tonk.operator).await.expect("it opens");
            let handle = session.handle();
            let disowned = tonk_migration::helpers::disown(handle, &tonk.operator).await;
            disowned.expect("nothing says that it is of this release");
            let earlier = handle.rekey_storage(0).perform(&tonk.operator).await;
            earlier.expect("it is laid out the earlier way");
        }
        crate::router::library::convert_space(&profile);

        let target = QueryTarget::Profile {
            branch: active.clone(),
        };
        let (page, mut frames) = tokio::sync::mpsc::unbounded_channel();
        let waits = {
            let state = state.clone();
            tokio::spawn(async move { move_when_reached(&state, &target, &page).await })
        };
        let mut said = serde_json::Value::Null;
        while said["reads"].is_null() {
            let frame = frames.recv().await.expect("it says what it waits for");
            said = serde_json::from_slice(&frame).expect("a frame is JSON");
        }
        let aside = said["reads"].as_str().expect("a name").to_owned();
        drop(frames);
        waits.await.expect("it ends").expect("the page is gone");

        let heads = async || {
            let tonk = state.read().await;
            let mut heads = Vec::new();
            for name in [&active, &aside] {
                let branch = tonk.reactor.profile_repository().branch(name);
                let session = branch.acquire(&tonk.operator).await.expect("it opens");
                heads.push(session.handle().revision());
            }
            heads
        };
        let before = heads().await;
        let key = {
            let tonk = state.read().await;
            let branch = tonk.reactor.profile_repository().branch(&aside);
            let session = branch.acquire(&tonk.operator).await.expect("it opens");
            let rows = session.state.stack().query();
            let rows = rows.select(Query::<AccountLink> {
                this: Term::var("this"),
                account: Term::var("account"),
            });
            let rows: Vec<AccountLink> = rows.perform(&tonk.operator).try_vec().await.unwrap();
            assert_eq!(rows.len(), 1, "it says that somebody is signed in");
            tonk.reactor.profile_key().to_owned()
        };

        let at = format!("{key}/branch/{aside}");
        let load = serde_json::json!({ "invoke": {
            "command": ":tonk/load", "record": { "path": "/" }, "this": "site:reader"
        } });
        let (status, answer) = transact(&state, &at, load).await;
        assert_eq!(status, axum::http::StatusCode::OK, "{answer}");
        let (app, _lsp) = crate::api_router_from_state(state.clone());
        let field = async |name| {
            crate::router::branch::tests::site_field(&app, &at, "site:reader", name).await
        };
        assert_eq!(field("path").await, Some("/".to_owned()));
        let repo = field("repo").await.expect("it says whose it is");
        assert!(repo.starts_with("profile:"), "{repo}");
        assert_eq!(heads().await, before, "nothing was committed");
    }

    /// The first read of a branch laid out the way an earlier dialog release
    /// wrote moves its storage; a second read finds it moved and moves
    /// nothing. What such a release stored that dialog no longer commits,
    /// rules among it, is covered by its own `transaction::migration` tests.
    ///
    /// Native only: it needs a whole worker state, which the native test
    /// fixture builds.
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    #[dialog_common::test]
    async fn the_first_read_moves_a_branch_laid_out_the_earlier_way() {
        let state = crate::router::command::tests::native::test_state().await;
        let tonk = state.read().await;
        let branch = tonk
            .reactor
            .profile_repository()
            .branch(&tonk.active_branch);
        crate::router::library::convert_space(&tonk.profile.did());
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

        // Asked for, as a trial build moves nothing by itself.
        crate::router::library::convert(&handle);
        migrate_while_opening(&tonk, branch)
            .await
            .expect("the first read moves it");
        assert!(
            !branch
                .migration_pending(&tonk.operator)
                .await
                .expect("the layout is read")
        );
        assert!(!handle.needs_migration(&tonk.operator).await.unwrap());

        assert!(
            matches!(branch.migrate_once(&tonk.operator).await, Ok(None)),
            "a second read does not upgrade again"
        );
    }
}
