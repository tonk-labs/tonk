//! Automerge documents: the element route, the command providers and
//! the sync hook.
//!
//! All behaviour lives in the host-neutral `tonk-document` crate; this
//! module only decides WHEN the worker calls it. The CLI calls the same
//! functions from its own write path, so a document command means the
//! same thing in both.
//!
//! The route is data plane, the class the pinned route table allows: an
//! element moves its content and the heads it last saw, with no user
//! intent to record as a fact. It is fixed to the document cell of one
//! entity, so a page can never reach a branch pointer through it, and
//! its path sits under `/api/repository/{repo}/branch/{branch}/…`, which
//! the portal fetch relay already gates by the guest's own reach.
//!
//! Elements hold no automerge. An element sends its content with the
//! heads it last saw; the edit is applied ON TOP OF THOSE HEADS, merged
//! with whatever the branch gained meanwhile, and the reply carries the
//! merged content plus `local` — the heads the element's own content now
//! corresponds to. An element that kept typing during the round trip
//! sends again from `local`, so nothing is applied twice and nothing is
//! lost.

use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, OnceLock};

use ::axum::{
    Json,
    body::Bytes,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use dialog_corpus::Entity;
use serde::{Deserialize, Serialize};
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
use tokio::sync::oneshot;
use tonk_common::log;
use tonk_document::engine::{Content, Edit, EditRequest, Format, Stamp, Table};
use tonk_document::session::{self, Snapshot};
use tonk_handler_macros::wasm_compat;

use super::{AppState, CommandEnv};
use crate::TonkWorkerError;
use crate::worker::TonkState;

/// How long after an element asked for a document the sync drain keeps
/// checking its remote cell. Documents nobody has open are not polled.
const REQUEST_WINDOW_SECONDS: f64 = 30.0;

/// Path parameters of the document route.
#[derive(Debug, Deserialize)]
pub struct DocumentPath {
    /// The repository.
    pub repo: String,
    /// The branch whose heads claim selects the version.
    pub branch: String,
    /// The document entity.
    pub entity: String,
}

/// Query parameters of a read.
#[derive(Debug, Default, Deserialize)]
pub struct ReadParams {
    /// The format to create the document with when the entity is not
    /// one yet. An element names its own; without it a missing document
    /// is 404.
    pub format: Option<String>,
    /// Space-separated heads of a past version to read instead of the
    /// branch's own. On a bytes write: heads the branch should advance
    /// to include once the bytes are merged.
    pub heads: Option<String>,
}

/// The media type of a raw automerge document: the second interface,
/// for code in a space that bundles its own pinned automerge.
const AUTOMERGE_BYTES: &str = "application/vnd.automerge";

/// The body of a write.
#[derive(Debug, Deserialize)]
pub struct WriteRequest {
    /// Stable gesture identity. Legacy callers may omit it, but cannot
    /// safely replay a write whose reply was lost.
    #[serde(default)]
    pub request: Option<EditRequest>,
    /// The heads the writer last saw. Absent = the branch's own.
    #[serde(default)]
    pub heads: Option<Vec<String>>,
    /// The edits, applied as one automerge change.
    pub edits: Vec<Edit>,
    /// The format to create with, as in [`ReadParams::format`].
    #[serde(default)]
    pub format: Option<String>,
}

/// A document as one branch sees it, on the wire.
#[derive(Debug, Serialize)]
pub struct DocumentResponse {
    /// `automerge/text@1` or `automerge/table@1` — or, with `readonly`,
    /// the newer format the branch claims.
    pub format: String,
    /// The format rule: the document is in a format newer than this app
    /// knows. It is shown through the shape the app does know, and every
    /// edit and command is refused until the app is updated.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub readonly: bool,
    /// The heads the branch is at.
    pub heads: Vec<String>,
    /// After a write: the heads the writer's own content corresponds to.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub local: Option<Vec<String>>,
    /// The markdown of a text document.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// The workbook of a table document.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub table: Option<Table>,
    /// After a write: the stored size in bytes.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub size: Option<usize>,
    /// Set once the document passed the size at which a host should
    /// warn; past `session::SIZE_LIMIT` edits are refused with 413.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub large: bool,
}

impl DocumentResponse {
    fn new(snapshot: Snapshot, local: Option<Vec<String>>) -> Self {
        let (text, table) = match snapshot.content {
            Content::Text(text) => (Some(text), None),
            Content::Table(table) => (None, Some(table)),
        };
        Self {
            readonly: snapshot.newer.is_some(),
            format: snapshot
                .newer
                .unwrap_or_else(|| snapshot.format.name().to_string()),
            heads: snapshot.heads,
            local,
            text,
            table,
            size: None,
            large: false,
        }
    }

    fn sized(mut self, size: usize) -> Self {
        self.size = Some(size);
        self.large = size > session::SIZE_WARNING;
        self
    }

    fn etag(&self) -> String {
        format!("\"{}\"", self.heads.join("."))
    }
}

type Key = (String, String, String);

#[derive(Default)]
struct Tracker {
    /// When an element last asked for a document, unix seconds.
    requested: HashMap<Key, f64>,
    /// Documents written here since their last successful sync pass.
    dirty: HashSet<Key>,
    /// Branches whose documents were scanned once this worker lifetime:
    /// the dirty set does not survive a restart, the cells do.
    scanned: HashSet<(String, String)>,
}

impl Tracker {
    fn needs_sync(&self, repo: &str, now: f64) -> bool {
        self.dirty.iter().any(|(r, _, _)| r == repo)
            || self
                .requested
                .iter()
                .any(|((r, _, _), at)| r == repo && now - at <= REQUEST_WINDOW_SECONDS)
    }
}

/// Branch watches carry heads, not document bytes. Keep active documents in
/// the sweep even when their repository's branch is already being watched.
pub(crate) fn needs_sync(repo: &str) -> bool {
    tracker()
        .lock()
        .is_ok_and(|tracker| tracker.needs_sync(repo, now_seconds()))
}

fn tracker() -> &'static Mutex<Tracker> {
    static TRACKER: OnceLock<Mutex<Tracker>> = OnceLock::new();
    TRACKER.get_or_init(Mutex::default)
}

fn now_seconds() -> f64 {
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    {
        js_sys::Date::now() / 1000.0
    }
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0.0, |elapsed| elapsed.as_secs_f64())
    }
}

fn key(repo: &str, branch: &str, entity: &Entity) -> Key {
    (repo.to_string(), branch.to_string(), entity.to_string())
}

fn note_requested(repo: &str, branch: &str, entity: &Entity) {
    if let Ok(mut tracker) = tracker().lock() {
        tracker
            .requested
            .insert(key(repo, branch, entity), now_seconds());
    }
}

pub(super) fn note_dirty(repo: &str, branch: &str, entity: &Entity) {
    if let Ok(mut tracker) = tracker().lock() {
        tracker.dirty.insert(key(repo, branch, entity));
    }
}

fn parse_entity(text: &str) -> Result<Entity, TonkWorkerError> {
    text.parse().map_err(|error| {
        TonkWorkerError::Router(format!("Invalid document entity '{text}': {error}"))
    })
}

fn parse_format(name: Option<&str>) -> Result<Option<Format>, TonkWorkerError> {
    match name {
        None => Ok(None),
        Some(name) => Format::parse(name)
            .map(Some)
            .ok_or_else(|| TonkWorkerError::Router(format!("Unknown document format '{name}'"))),
    }
}

/// 413 in the worker's error body shape. Kept here rather than as a
/// `TonkWorkerError` variant: no other route can produce it.
fn too_large(error: &session::SessionError) -> Response {
    (
        StatusCode::PAYLOAD_TOO_LARGE,
        Json(serde_json::json!({
            "error": {
                "kind": "too_large",
                "message": error.to_string(),
                "code": "DOCUMENT_TOO_LARGE",
            }
        })),
    )
        .into_response()
}

fn wants_bytes(headers: &HeaderMap, name: header::HeaderName) -> bool {
    headers
        .get(name)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.starts_with(AUTOMERGE_BYTES))
}

fn session_error(error: session::SessionError) -> TonkWorkerError {
    use session::SessionError;
    match error {
        SessionError::NotADocument(_) => TonkWorkerError::NotFound(error.to_string()),
        SessionError::UnknownFormat(..) => TonkWorkerError::Conflict(error.to_string()),
        SessionError::Document(_) => TonkWorkerError::Router(error.to_string()),
        other => TonkWorkerError::Internal(other.to_string()),
    }
}

/// The writer's stamp: this profile, now.
pub(super) fn stamp(tonk: &TonkState) -> Stamp {
    Stamp {
        author: Some(tonk.profile.did().to_string()),
        time: now_seconds() as i64,
    }
}

/// Acquire the reactor's session for `repo`/`branch`; an empty `repo`
/// is the profile repository, as in [`super::CommandOrigin`].
async fn acquire(
    tonk: &TonkState,
    repo: &str,
    branch: &str,
) -> Result<dialog_reactor::BranchSession, TonkWorkerError> {
    let reference = if repo.is_empty() {
        tonk.reactor.profile_repository().branch(branch)
    } else {
        tonk.reactor.repository(repo).branch(branch)
    };
    reference
        .acquire(&tonk.operator)
        .await
        .map_err(|error| TonkWorkerError::NotFound(format!("branch {repo}/{branch}: {error}")))
}

/// Refresh the mirror of `entity` and let subscribers know.
pub(super) async fn refresh_mirror(
    tonk: &TonkState,
    session: &dialog_reactor::BranchSession,
    entity: &Entity,
) {
    match session::mirror(session.handle(), entity, &tonk.operator).await {
        Ok(_) => {
            session.poll(&tonk.operator).await;
        }
        Err(error) => log!("document mirror of {entity} failed: {error}"),
    }
}

/// `GET /api/repository/{repo}/branch/{branch}/document/{entity}`
///
/// The document as this branch sees it. `If-None-Match` with the last
/// ETag answers 304 when the branch's heads did not move; the request
/// never leaves the device, so an element can watch cheaply.
#[wasm_compat]
pub async fn read(
    State(state): State<AppState>,
    Path(path): Path<DocumentPath>,
    Query(params): Query<ReadParams>,
    headers: HeaderMap,
) -> Result<Response, TonkWorkerError> {
    let entity = parse_entity(&path.entity)?;
    let create = parse_format(params.format.as_deref())?;
    let tonk = state.read().await;
    let session = acquire(&tonk, &path.repo, &path.branch).await?;
    note_requested(&path.repo, &path.branch, &entity);

    if wants_bytes(&headers, header::ACCEPT) {
        let bytes = session::bytes(session.handle(), &entity, &tonk.operator)
            .await
            .map_err(session_error)?;
        return Ok(([(header::CONTENT_TYPE, AUTOMERGE_BYTES)], bytes).into_response());
    }
    if let Some(heads) = params
        .heads
        .as_deref()
        .filter(|heads| !heads.trim().is_empty())
    {
        // A past version: read-only, and never the branch's business.
        let heads = tonk_document::formula::parse_heads(heads);
        let snapshot = session::read_at(session.handle(), &entity, &heads, &tonk.operator)
            .await
            .map_err(session_error)?;
        let body = DocumentResponse::new(snapshot, None);
        let etag = body.etag();
        return Ok(([(header::ETAG, etag)], Json(body)).into_response());
    }

    let before = session.handle().revision();
    let snapshot = session::read(session.handle(), &entity, create, &tonk.operator)
        .await
        .map_err(session_error)?;
    if session.handle().revision() != before {
        // The open declared or converted the document.
        note_dirty(&path.repo, &path.branch, &entity);
        tonk.sync_queue
            .mark_dirty(&path.repo, super::sync::now_millis());
    }

    refresh_mirror(&tonk, &session, &entity).await;

    let body = DocumentResponse::new(snapshot, None);
    let etag = body.etag();
    let unchanged = headers
        .get(header::IF_NONE_MATCH)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|seen| seen == etag);
    if unchanged {
        return Ok((StatusCode::NOT_MODIFIED, [(header::ETAG, etag)]).into_response());
    }
    Ok(([(header::ETAG, etag)], Json(body)).into_response())
}

/// `POST /api/repository/{repo}/branch/{branch}/document/{entity}`
///
/// Apply edits on top of the heads the writer last saw.
#[wasm_compat]
pub async fn write(
    State(state): State<AppState>,
    Path(path): Path<DocumentPath>,
    Query(params): Query<ReadParams>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, TonkWorkerError> {
    let entity = parse_entity(&path.entity)?;
    if wants_bytes(&headers, header::CONTENT_TYPE) {
        return merge(state, path, entity, params, body).await;
    }
    let request: WriteRequest = serde_json::from_slice(&body)
        .map_err(|error| TonkWorkerError::Router(format!("invalid document write: {error}")))?;
    let create = parse_format(request.format.as_deref())?;
    let tonk = state.read().await;
    let session = acquire(&tonk, &path.repo, &path.branch).await?;
    note_requested(&path.repo, &path.branch, &entity);

    let written = if let Some(identity) = &request.request {
        let heads = request.heads.as_deref().ok_or_else(|| {
            TonkWorkerError::Router("identified document writes require heads".into())
        })?;
        if identity.id.is_empty() || identity.id.len() > 128 {
            return Err(TonkWorkerError::Router(
                "invalid document request id".into(),
            ));
        }
        session::write_request(
            session.handle(),
            &entity,
            create,
            heads,
            &request.edits,
            &stamp(&tonk),
            identity,
            &tonk.operator,
        )
        .await
    } else {
        session::write(
            session.handle(),
            &entity,
            create,
            request.heads.as_deref(),
            &request.edits,
            &stamp(&tonk),
            &tonk.operator,
        )
        .await
    };
    let written = match written {
        Err(error @ session::SessionError::TooLarge { .. }) => return Ok(too_large(&error)),
        other => other.map_err(session_error)?,
    };

    note_dirty(&path.repo, &path.branch, &entity);
    tonk.sync_queue
        .mark_dirty(&path.repo, super::sync::now_millis());
    refresh_mirror(&tonk, &session, &entity).await;

    let body = DocumentResponse::new(written.snapshot, Some(written.local)).sized(written.size);
    let etag = body.etag();
    Ok(([(header::ETAG, etag)], Json(body)).into_response())
}

/// A bytes write: `Content-Type: application/vnd.automerge`. The bytes
/// are MERGED into the cell, never stored over it, so code with its own
/// automerge cannot overwrite another writer. `?heads=` then advances
/// the branch to include those heads; without it the branch stays where
/// it is and the changes wait in the cell.
async fn merge(
    state: AppState,
    path: DocumentPath,
    entity: Entity,
    params: ReadParams,
    body: Bytes,
) -> Result<Response, TonkWorkerError> {
    let tonk = state.read().await;
    let session = acquire(&tonk, &path.repo, &path.branch).await?;
    note_requested(&path.repo, &path.branch, &entity);

    let heads = params
        .heads
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .map(tonk_document::formula::parse_heads);
    if let Some(heads) = &heads {
        // Only publish heads supplied in this request.
        tonk_document::engine::Document::load(&body)
            .and_then(|mut supplied| supplied.normalize(heads))
            .map_err(|error| TonkWorkerError::Router(error.to_string()))?;
    }
    match session::merge_bytes(session.handle(), &entity, &body, &tonk.operator).await {
        Err(error @ session::SessionError::TooLarge { .. }) => return Ok(too_large(&error)),
        other => other.map_err(session_error)?,
    }
    let snapshot = match heads {
        Some(heads) => {
            session::adopt_heads(session.handle(), &entity, &heads, &tonk.operator).await
        }
        None => session::read(session.handle(), &entity, None, &tonk.operator).await,
    }
    .map_err(session_error)?;

    note_dirty(&path.repo, &path.branch, &entity);
    tonk.sync_queue
        .mark_dirty(&path.repo, super::sync::now_millis());
    refresh_mirror(&tonk, &session, &entity).await;

    let body = DocumentResponse::new(snapshot, None);
    let etag = body.etag();
    Ok(([(header::ETAG, etag)], Json(body)).into_response())
}

/// Run one document command on the branch it fired in. The behaviour
/// is `tonk_document::command::run`, the same function the CLI calls;
/// this wrapper adds what only the worker has — the sync queue, the
/// mirror and the subscription poll. A refused edit (no match, two
/// matches, a bad path) changes nothing and is reported as an overlay
/// fact on the command's own entity, so the page that asked can read
/// why.
async fn run(
    env: &CommandEnv,
    request: tonk_document::command::Request,
) -> tonk_schema::invocation::Outcome {
    use tonk_schema::invocation::{Done, Failure};
    let origin = env.origin().clone();
    let document = request.document.clone();
    let tonk = env.state().read().await;
    let session = match acquire(&tonk, &origin.repo, &origin.branch).await {
        Ok(session) => session,
        Err(error) => return Err(Failure::new(error.to_string())),
    };
    let result =
        tonk_document::command::run(session.handle(), &tonk.operator, &stamp(&tonk), &request)
            .await;
    match result {
        Ok(_) => {
            note_dirty(&origin.repo, &origin.branch, &document);
            if !origin.repo.is_empty() {
                tonk.sync_queue
                    .mark_dirty(&origin.repo, super::sync::now_millis());
            }
            refresh_mirror(&tonk, &session, &document).await;
            Done::with(document)
        }
        Err(error) => {
            log!("document command on {document} refused: {error}");
            session.state.assert_overlay(session::failure(
                &request.command,
                &document,
                &error.to_string(),
            ));
            session.poll(&tonk.operator).await;
            Err(Failure::new(error.to_string()))
        }
    }
}

macro_rules! document_provider {
    ($command:ty) => {
        #[dialog_capability::provider]
        impl dialog_capability::Provider<$command> for CommandEnv {
            async fn execute(&self, command: $command) -> tonk_schema::invocation::Outcome {
                run(self, command.into()).await
            }
        }
    };
}

document_provider!(tonk_schema::command::DocumentReplace);
document_provider!(tonk_schema::command::DocumentInsert);
document_provider!(tonk_schema::command::DocumentSplice);
document_provider!(tonk_schema::command::DocumentPut);
document_provider!(tonk_schema::command::DocumentRemove);
document_provider!(tonk_schema::command::DocumentRestore);

/// The document half of a repository's sync sweep: run the sync pass
/// for every document of `branch` that is dirty or that an element
/// asked for lately. Called after the branch itself reconciled, so the
/// heads claims a pull brought in can be shown as soon as their bytes
/// land.
pub(crate) async fn prepare_mirrors(tonk: &TonkState, branch: crate::reactor::BranchReference<'_>) {
    let Ok(session) = branch.acquire(&tonk.operator).await else {
        return;
    };
    let Ok(documents) = session::documents(session.handle(), &tonk.operator).await else {
        return;
    };
    // User-defined concepts/rules may join any document mirror. Prepare
    // on query, not startup; schema-dependency narrowing can be added
    // later without changing the mirror contract.
    for (entity, _) in documents {
        note_requested(branch.repository.name(), branch.name, &entity);
        refresh_mirror(tonk, &session, &entity).await;
    }
}

pub(crate) async fn sync_documents(
    state: &AppState,
    repo: &str,
    branch: &str,
) -> Result<(), String> {
    let tonk = state.read().await;
    let session = acquire(&tonk, repo, branch)
        .await
        .map_err(|error| error.to_string())?;
    let handle = session.handle();

    let first_scan = tracker()
        .lock()
        .map(|mut tracker| {
            tracker
                .scanned
                .insert((repo.to_string(), branch.to_string()))
        })
        .unwrap_or(false);

    let mut candidates: HashSet<String> = HashSet::new();
    if let Ok(tracker) = tracker().lock() {
        let now = now_seconds();
        for ((r, b, entity), at) in &tracker.requested {
            if r == repo && b == branch && now - at <= REQUEST_WINDOW_SECONDS {
                candidates.insert(entity.clone());
            }
        }
        for (r, b, entity) in &tracker.dirty {
            if r == repo && b == branch {
                candidates.insert(entity.clone());
            }
        }
    }
    if first_scan {
        // Claims-era prose bodies and workbooks convert once: a
        // document-mode view matches on the format claim, so until then
        // an old entity renders nothing.
        match session::adopt_legacy(handle, &tonk.operator).await {
            Ok(0) => {}
            Ok(converted) => {
                log!("converted {converted} claims-era documents in {repo}/{branch}");
                tonk.sync_queue.mark_dirty(repo, super::sync::now_millis());
            }
            Err(error) => log!("document conversion in {repo}/{branch} failed: {error}"),
        }
        // After a restart the dirty set is gone but the cells are not:
        // find unpublished work once. Mirrors are built on open/query.
        match session::documents(handle, &tonk.operator).await {
            Ok(documents) => {
                for (entity, _) in documents {
                    if session::is_dirty(handle, &entity, &tonk.operator)
                        .await
                        .unwrap_or(false)
                    {
                        candidates.insert(entity.to_string());
                    }
                }
            }
            Err(error) => log!("document scan of {repo}/{branch} failed: {error}"),
        }
    }

    let mut failed = false;
    for text in candidates {
        let Ok(entity) = text.parse::<Entity>() else {
            continue;
        };
        match session::sync(handle, &entity, &tonk.operator).await {
            Ok(outcome) => {
                let dirty = session::is_dirty(handle, &entity, &tonk.operator)
                    .await
                    .unwrap_or(true);
                if let Ok(mut tracker) = tracker().lock() {
                    if dirty {
                        tracker.dirty.insert(key(repo, branch, &entity));
                    } else {
                        tracker.dirty.remove(&key(repo, branch, &entity));
                    }
                }
                // A branch pull can move heads using bytes already in
                // the cell; that also changes the mirror.
                let _ = outcome;
                refresh_mirror(&tonk, &session, &entity).await;
            }
            Err(error) => {
                log!("document sync of {entity} in {repo}/{branch} failed: {error}");
                failed = true;
            }
        }
    }
    if failed {
        Err(format!("documents of '{repo}/{branch}' did not fully sync"))
    } else {
        Ok(())
    }
}

#[cfg(all(test, not(all(target_arch = "wasm32", target_os = "unknown"))))]
mod tests {
    use super::*;

    #[test]
    fn it_sweeps_active_documents_even_when_the_branch_is_watched() {
        let mut tracker = Tracker::default();
        let key = (
            "space".to_string(),
            "main".to_string(),
            "id:doc".to_string(),
        );
        assert!(!tracker.needs_sync("space", 100.0));
        tracker.requested.insert(key.clone(), 100.0);
        assert!(tracker.needs_sync("space", 100.0 + REQUEST_WINDOW_SECONDS));
        assert!(!tracker.needs_sync("another-space", 100.0));
        assert!(!tracker.needs_sync("space", 101.0 + REQUEST_WINDOW_SECONDS));
        tracker.dirty.insert(key);
        assert!(tracker.needs_sync("space", 101.0 + REQUEST_WINDOW_SECONDS));
    }

    use crate::router::CommandOrigin;
    use crate::router::command::invoke_commands;
    use crate::router::command::tests::native::test_state;
    use ::axum::body::to_bytes;
    use dialog_corpus::{Changes, Statement as _};
    use dialog_query::{Output as _, Query as ConceptQuery, Term, the};
    use tonk_schema::Replica;
    use tonk_schema::prelude::DidExt as _;

    /// Create a space through the real command and return its repo key.
    async fn space(state: &AppState) -> String {
        let mut changes = Changes::new();
        the!("xyz.tonk.command.create-space/name")
            .of("cmd:create".parse::<Entity>().unwrap())
            .is("Documents".to_string())
            .assert(&mut changes);
        invoke_commands(state, CommandOrigin::default(), changes).await;

        let tonk = state.read().await;
        let meta = tonk
            .reactor
            .profile_repository()
            .branch("main")
            .acquire(&tonk.operator)
            .await
            .unwrap();
        let rows: Vec<Replica> = meta
            .handle()
            .query()
            .select(ConceptQuery::<Replica> {
                this: Term::var("this"),
                subject: Term::var("subject"),
                profile: Term::var("profile"),
                kind: Term::var("kind"),
            })
            .perform(&tonk.operator)
            .try_vec()
            .await
            .unwrap();
        let subject: dialog_varsig::Did = rows
            .into_iter()
            .find(|replica| replica.kind == Replica::repository_kind())
            .and_then(|replica| replica.subject.0.to_string().parse().ok())
            .expect("the space was created");
        subject.repo_key().to_owned()
    }

    fn path(repo: &str) -> Path<DocumentPath> {
        Path(DocumentPath {
            repo: repo.to_string(),
            branch: "main".to_string(),
            entity: "id:prose/doc".to_string(),
        })
    }

    async fn json(response: Response) -> serde_json::Value {
        let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        serde_json::from_slice(&bytes).unwrap()
    }

    async fn post(state: &AppState, repo: &str, body: serde_json::Value) -> serde_json::Value {
        let response = write(
            State(state.clone()),
            path(repo),
            Query(ReadParams::default()),
            HeaderMap::new(),
            Bytes::from(body.to_string()),
        )
        .await
        .expect("the write is accepted");
        json(response).await
    }

    fn heads(value: &serde_json::Value, field: &str) -> Vec<String> {
        serde_json::from_value(value[field].clone()).unwrap()
    }

    #[dialog_common::test]
    async fn it_replays_a_document_request_after_a_lost_reply() {
        let state = test_state().await;
        let repo = space(&state).await;
        let initial = post(
            &state,
            &repo,
            serde_json::json!({"format":"automerge/text@1", "edits":[]}),
        )
        .await;
        let request = serde_json::json!({"heads":initial["heads"], "request":{"id":"one-gesture", "time":123}, "edits":[{"edit":"set-text", "text":"hello"}]});
        let first = post(&state, &repo, request.clone()).await;
        let retry = post(&state, &repo, request).await;
        assert_eq!(retry["text"], "hello");
        assert_eq!(retry["local"], first["local"]);
        assert_eq!(retry["size"], first["size"]);
    }

    #[dialog_common::test]
    async fn review_document_route_accepts_json_below_document_size_limit() {
        use axum::{body::Body, http::Request};
        use tower::ServiceExt;
        let state = test_state().await;
        let repo = space(&state).await;
        let (router, _) = crate::router::api_router_from_state(state);
        let body = serde_json::json!({"format":"automerge/text@1", "edits":[{"edit":"set-text","text":"x".repeat(2 * 1024 * 1024)}]}).to_string();
        let response = router
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!(
                        "/api/repository/{repo}/branch/main/document/id%3Areview%2Flarge"
                    ))
                    .header("content-type", "application/json")
                    .body(Body::from(body))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            response.status(),
            StatusCode::OK,
            "a 2 MiB text is below the advertised 8 MiB document limit"
        );
    }

    #[dialog_common::test]
    async fn review_opening_an_existing_document_rebuilds_its_mirror() {
        use dialog_query::{DynamicAttributeQuery, Relation};
        let state = test_state().await;
        let repo = space(&state).await;
        post(&state, &repo, serde_json::json!({"format":"automerge/text@1", "edits":[{"edit":"set-text","text":"mirror me"}]})).await;
        {
            let tonk = state.read().await;
            let session = acquire(&tonk, &repo, "main").await.unwrap();
            session.handle().overlay().retain_entities(|_| false);
        }
        let opened = json(
            read(
                State(state.clone()),
                path(&repo),
                Query(ReadParams::default()),
                HeaderMap::new(),
            )
            .await
            .unwrap(),
        )
        .await;
        assert_eq!(opened["text"], "mirror me");
        let tonk = state.read().await;
        let session = acquire(&tonk, &repo, "main").await.unwrap();
        let query = DynamicAttributeQuery::new(
            Term::from(session::TEXT.parse::<Relation>().unwrap()),
            Term::var("of"),
            Term::var("is"),
            Term::var("cause"),
            None,
        );
        let rows = session
            .handle()
            .query()
            .select(query)
            .perform(&tonk.operator)
            .try_vec()
            .await
            .unwrap();
        assert_eq!(
            rows.len(),
            1,
            "opening a stored document must fill the query mirror after a fresh session"
        );

        // A query without any preceding element GET must prepare it too.
        session.handle().overlay().clear();
        prepare_mirrors(&tonk, tonk.reactor.repository(&repo).branch("main")).await;
        let mirror_query = || {
            DynamicAttributeQuery::new(
                Term::from(session::TEXT.parse::<Relation>().unwrap()),
                Term::var("of"),
                Term::var("is"),
                Term::var("cause"),
                None,
            )
        };
        assert_eq!(
            session
                .handle()
                .query()
                .select(mirror_query())
                .perform(&tonk.operator)
                .try_vec()
                .await
                .unwrap()
                .len(),
            1
        );

        // Simulate a branch update whose bytes are already local. A
        // sync with no pulled bytes still has to refresh its mirror.
        session::write(
            session.handle(),
            &"id:prose/doc".parse().unwrap(),
            None,
            None,
            &[Edit::SetText {
                text: "changed elsewhere".into(),
            }],
            &Stamp::default(),
            &tonk.operator,
        )
        .await
        .unwrap();
        drop(tonk);
        sync_documents(&state, &repo, "main").await.unwrap();
        let tonk = state.read().await;
        let rows = session
            .handle()
            .query()
            .select(mirror_query())
            .perform(&tonk.operator)
            .try_vec()
            .await
            .unwrap();
        let values = format!("{rows:?}");
        assert!(values.contains("changed elsewhere") && !values.contains("mirror me"));
    }

    #[dialog_common::test]
    async fn it_serves_a_document_to_an_element_and_runs_a_command_on_it() {
        let state = test_state().await;
        let repo = space(&state).await;

        // A missing document is 404 until a caller names a format.
        let missing = read(
            State(state.clone()),
            path(&repo),
            Query(ReadParams::default()),
            HeaderMap::new(),
        )
        .await;
        assert!(matches!(missing, Err(TonkWorkerError::NotFound(_))));

        // The element's first write creates it.
        let first = post(
            &state,
            &repo,
            serde_json::json!({ "format": "automerge/text@1", "edits": [{ "edit": "set-text", "text": "hello world" }] }),
        )
        .await;
        assert_eq!(first["text"], "hello world");
        assert_eq!(first["format"], "automerge/text@1");

        // A read returns the same heads; the ETag answers 304 after.
        let response = read(
            State(state.clone()),
            path(&repo),
            Query(ReadParams::default()),
            HeaderMap::new(),
        )
        .await
        .unwrap();
        let etag = response.headers().get(header::ETAG).unwrap().clone();
        let body = json(response).await;
        assert_eq!(heads(&body, "heads"), heads(&first, "heads"));
        let mut seen = HeaderMap::new();
        seen.insert(header::IF_NONE_MATCH, etag);
        let again = read(
            State(state.clone()),
            path(&repo),
            Query(ReadParams::default()),
            seen,
        )
        .await
        .unwrap();
        assert_eq!(again.status(), StatusCode::NOT_MODIFIED);

        // An agent asserts `document/replace`: the same command a page
        // sends through /transact, dispatched on the space's own branch.
        let mut command = Changes::new();
        let this: Entity = "cmd:replace".parse().unwrap();
        the!("xyz.tonk.document.replace/document")
            .of(this.clone())
            .is("id:prose/doc".parse::<Entity>().unwrap())
            .assert(&mut command);
        the!("xyz.tonk.document.replace/find")
            .of(this.clone())
            .is("world".to_string())
            .assert(&mut command);
        the!("xyz.tonk.document.replace/with")
            .of(this)
            .is("there".to_string())
            .assert(&mut command);
        let origin = CommandOrigin {
            repo: repo.clone(),
            branch: "main".to_string(),
            client: None,
        };
        invoke_commands(&state, origin, command).await;

        let after = json(
            read(
                State(state.clone()),
                path(&repo),
                Query(ReadParams::default()),
                HeaderMap::new(),
            )
            .await
            .unwrap(),
        )
        .await;
        assert_eq!(
            after["text"], "hello there",
            "the command edited the document"
        );

        // The element, which still holds the OLD heads, sends its own
        // edit: both survive.
        let merged = post(
            &state,
            &repo,
            serde_json::json!({ "heads": heads(&first, "heads"), "edits": [{ "edit": "set-text", "text": "oh hello world" }] }),
        )
        .await;
        assert_eq!(merged["text"], "oh hello there");
        assert_ne!(heads(&merged, "local"), heads(&merged, "heads"));
        assert!(merged["size"].as_u64().unwrap() > 0);
        assert!(
            merged.get("large").is_none(),
            "a small document is not flagged"
        );

        // History: the first version is still readable, and reading it
        // does not move the branch.
        let past = json(
            read(
                State(state.clone()),
                path(&repo),
                Query(ReadParams {
                    format: None,
                    heads: Some(heads(&first, "heads").join(" ")),
                }),
                HeaderMap::new(),
            )
            .await
            .unwrap(),
        )
        .await;
        assert_eq!(past["text"], "hello world");
        assert_eq!(heads(&past, "heads"), heads(&first, "heads"));
    }

    #[dialog_common::test]
    async fn it_exchanges_bytes_with_code_that_bundles_its_own_automerge() {
        use tonk_document::engine::Document;

        let state = test_state().await;
        let repo = space(&state).await;
        let first = post(
            &state,
            &repo,
            serde_json::json!({ "format": "automerge/text@1", "edits": [{ "edit": "set-text", "text": "base" }] }),
        )
        .await;

        let mut accept = HeaderMap::new();
        accept.insert(header::ACCEPT, AUTOMERGE_BYTES.parse().unwrap());
        let response = read(
            State(state.clone()),
            path(&repo),
            Query(ReadParams::default()),
            accept,
        )
        .await
        .unwrap();
        assert_eq!(
            response.headers().get(header::CONTENT_TYPE).unwrap(),
            AUTOMERGE_BYTES
        );
        let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();

        // The space's own automerge edits its copy and sends it back.
        let mut theirs = Document::load(&bytes).unwrap();
        let line = theirs
            .edit_all(
                &heads(&first, "heads"),
                &Stamp {
                    author: None,
                    time: 2,
                },
                &[Edit::SetText {
                    text: "base theirs".into(),
                }],
            )
            .unwrap();
        let mut content_type = HeaderMap::new();
        content_type.insert(header::CONTENT_TYPE, AUTOMERGE_BYTES.parse().unwrap());
        let merged = json(
            write(
                State(state.clone()),
                path(&repo),
                Query(ReadParams {
                    format: None,
                    heads: Some(line.join(" ")),
                }),
                content_type,
                Bytes::from(theirs.save()),
            )
            .await
            .unwrap(),
        )
        .await;
        assert_eq!(merged["text"], "base theirs");
        assert_eq!(heads(&merged, "heads"), line);
    }
}
