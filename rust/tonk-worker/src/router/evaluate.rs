//! Evaluate route — takes a document of Dialog notation and runs it
//! against the branch: answers what it asks, writes what it writes.
//!
//! The document is checked and run by [`tonk_document`]. This module is
//! the axum adapter: a document with a fault is a 400 that names each at
//! its line, one that writes takes its turn with the branch's other
//! writers, and subscriptions are polled after the commit so SSE
//! subscribers see the new state.
//!
//! Post-commit behavior mirrors `/transact`: the document's
//! transient facts (commands) are dispatched to their registered
//! providers after the commit, and a commit that moved the tree
//! marks the repo dirty so the next sync drain pushes it.
//!
//! The libraries a space is seeded with go through
//! [`evaluate_on_branch_with`].

use ::axum::{
    Extension, Json,
    body::Bytes,
    extract::{Path, State},
    http::HeaderMap,
};
use dialog_corpus::Changes;
use dialog_repository::{Effect, RepositoryExt as _, Revision};
use serde::Deserialize;
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
use tokio::sync::oneshot;
use tonk_common::log;
use tonk_document::{Document as Notation, Failed, Severity};
use tonk_evaluator::evaluate::{EvaluateError, SyntaxEvaluateExt};
use tonk_handler_macros::wasm_compat;
use tonk_notation::Syntax;

use super::AppState;
use crate::TonkWorkerError;
use crate::broadcast::{Notification, broadcast};

// Re-export the response and match types so router consumers
// (router.rs, browser clients via wasm-bindgen) name them
// through this module rather than reaching into tonk-schema.
pub use tonk_evaluator::evaluate::{CommitSummary, QueryMatchBlock, QueryResult};
pub use tonk_worker_api::{Commits, EvaluateResponse};

/// What seeding a library answered.
#[derive(Debug, Clone, PartialEq)]
pub struct SeedResponse {
    /// Revision of the branch before the commit, if any.
    pub revision_before: Option<Revision>,
    /// Revision of the branch after the commit.
    pub revision_after: Option<Revision>,
    /// Per-source-expression matches before the commit.
    pub matches_before: Vec<QueryMatchBlock>,
    /// Per-source-expression matches after it.
    pub matches_after: Vec<QueryMatchBlock>,
    /// Number of claims plus entities the library touched.
    pub commits: CommitSummary,
}

/// Path parameters for the evaluate route.
#[derive(Debug, Deserialize)]
pub struct EvaluatePath {
    /// The repository name.
    pub repo: String,
    /// The branch name.
    pub branch: String,
}

/// Path parameters for the profile-side evaluate route. The
/// profile is a singleton — no `repo` segment.
#[derive(Debug, Deserialize)]
pub struct ProfileEvaluatePath {
    /// The branch name.
    pub branch: String,
}

/// Query-string parameters for the evaluate route. Today the only
/// option is `transact`, which lets the caller suppress the
/// commit step so auto-fire evaluates (e.g. when the editor
/// settles after an edit) can project what *would* happen
/// without applying mutations the user hasn't confirmed.
#[derive(Debug, Deserialize)]
pub struct EvaluateQuery {
    /// When `false`, run analysis + queries + planning but
    /// drop the dialog transaction instead of committing.
    /// `commits.claims` will be `0` and `revision_after ==
    /// revision_before`. The editor's auto-evaluate uses this
    /// so an in-progress edit can project results without
    /// applying mutations the user hasn't confirmed.
    ///
    /// Defaults to `true` so existing callers keep today's
    /// behavior. Accepts `true`/`false`, `1`/`0`, `yes`/`no`.
    #[serde(default = "default_true", deserialize_with = "deserialize_bool")]
    pub transact: bool,
    /// With `transact=false`: answer `matches_after` as the document
    /// would leave the branch, and in `commits.claims` how many claims it
    /// would write, still committing nothing (`revision_after ==
    /// revision_before`). It costs a second match pass, so the editor's
    /// per-keystroke dry run leaves it off. Ignored when committing.
    #[serde(default, deserialize_with = "deserialize_bool")]
    pub preview: bool,
    /// Refuse, before it commits, a document that runs a key command
    /// ([`super::command::key_command_attributes`]): it is answered
    /// `403` `KEY_COMMAND_NOT_CONFIRMED` and nothing is written. A hosted
    /// agent's writer sets it on every write but a confirmed one.
    #[serde(default, deserialize_with = "deserialize_bool")]
    pub refuse_key_commands: bool,
    /// Set only by the conditional JSON endpoint. Outer None means unconditional;
    /// Some(None) requires an empty branch, Some(Some(revision)) an exact head.
    #[serde(skip)]
    pub expected_revision: Option<Option<Revision>>,
}

impl Default for EvaluateQuery {
    fn default() -> Self {
        Self {
            transact: true,
            preview: false,
            refuse_key_commands: false,
            expected_revision: None,
        }
    }
}

fn default_true() -> bool {
    true
}

/// Deserialize a query-string boolean from the loose forms a
/// browser query string might carry — `true`, `false`, `1`,
/// `0`, `yes`, `no`. Anything else falls back to `true` so a
/// stray value can't accidentally suppress the commit.
fn deserialize_bool<'de, D: serde::Deserializer<'de>>(de: D) -> Result<bool, D::Error> {
    let raw = String::deserialize(de)?;
    Ok(!matches!(
        raw.to_ascii_lowercase().as_str(),
        "false" | "0" | "no"
    ))
}

/// `POST /api/repository/{repo}/branch/{branch}/evaluate`
///
/// Body: a document of Dialog notation — any mix of questions and
/// writes. Returns what each form answers and a commit summary in one
/// response.
#[wasm_compat]
pub async fn evaluate(
    State(state): State<AppState>,
    Path(path): Path<EvaluatePath>,
    axum::extract::Query(query): axum::extract::Query<EvaluateQuery>,
    client: Option<Extension<super::ClientId>>,
    lifetime: Option<Extension<crate::worker::FetchLifetime>>,
    _headers: HeaderMap,
    body: Bytes,
) -> Result<Json<EvaluateResponse>, TonkWorkerError> {
    if super::names_profile(&state, &path.repo).await {
        let path = ProfileEvaluatePath {
            branch: path.branch,
        };
        return evaluate_profile(
            State(state),
            Path(path),
            axum::extract::Query(query),
            client,
            lifetime,
            _headers,
            body,
        )
        .await;
    }
    log!(
        "evaluate repo={}, branch={}, transact={}",
        path.repo,
        path.branch,
        query.transact
    );
    let (response, commands) = {
        // A READ lock, not a write lock. `tokio`'s `RwLock` is write-preferring, so
        // a single write-lock holder stalls every new reader — a boot-time evaluate
        // (or the editor's auto-evaluate) blocked every concurrent `query` for its
        // whole duration. `evaluate_on_branch` reaches the branch through the reactor
        // (its own per-branch locks) and never mutates `TonkState`, so shared access
        // suffices — same as `query`/`transact`/`sync`. The committing path serializes
        // on the branch transactor itself (see `evaluate_on_branch`).
        // A clone rather than the guard itself: mounting a space on first use
        // can pull it over the network, and no guard is held across that.
        let tonk_state = state.read().await.clone();
        super::adopt::mount_on_first_use(&tonk_state, &state, &path.repo).await;
        let tonk_branch = tonk_state
            .reactor
            .repository(&path.repo)
            .branch(&path.branch);
        let client = client.as_ref().map(|Extension(id)| id.clone());
        let (response, commands) =
            evaluate_on_branch(&tonk_state, tonk_branch, client, body, query).await?;

        // A commit moves the branch head. Announce it on the branch's
        // channel so subscribed UIs refresh their revision/sync-state
        // badges without a full refetch (which would tear down the
        // editor). Pure queries and dry runs leave `revision_after ==
        // revision_before`, so they announce nothing.
        if let Some(revision) = &response.0.revision_after
            && response.0.revision_before.as_ref() != Some(revision)
        {
            // The commit scheduled a subscription poll; drain it so
            // subscribers see the change as an incremental delta. Without
            // this, a committing `/evaluate` leaves the delta uncomputed —
            // the branch broadcast below still fires, so UIs reconnect and
            // re-render a STALE snapshot instead of applying the new value
            // (mirrors the drain `/transact` does after its commit).
            tonk_state
                .reactor
                .run_scheduled_polls(&tonk_state.operator)
                .await;

            broadcast(
                &format!("/api/repository/{}/branch/{}", path.repo, path.branch),
                &Notification {
                    branch: path.branch.clone(),
                    revision: revision.clone(),
                },
            );
            broadcast(
                crate::broadcast::LOCAL_COMMIT_CHANNEL,
                &Notification {
                    branch: path.branch.clone(),
                    revision: revision.clone(),
                },
            );
        }
        (response, commands)
    };

    // Mark the repo dirty so the next sync drain pushes the new commits —
    // only when the commit actually moved the tree, mirroring `/transact`.
    if response.0.revision_before.as_ref().map(|r| &r.tree)
        != response.0.revision_after.as_ref().map(|r| &r.tree)
    {
        let tonk_state = state.read().await;
        tonk_state
            .sync_queue
            .mark_dirty(&path.repo, super::sync::now_millis());
    }

    // Run the commands the document's commit landed in the branch's
    // `channel:` layer, mirroring `/transact`: detached so a slow
    // handler never delays the response, with the origin carrying the
    // branch this commit landed in and the client that asked.
    if let Some(effect) = commands {
        let origin = super::CommandOrigin {
            repo: path.repo,
            branch: path.branch,
            client: client.map(|Extension(id)| id),
        };
        super::transact::run_commands_detached(
            state,
            origin,
            Some(super::transact::Pending::Landed(effect)),
            lifetime,
        )
        .await;
    }
    Ok(response)
}

/// Explicit conditional endpoint: an older worker returns 404, never an
/// unconditional write with a silently ignored query parameter.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConditionalEvaluateRequest {
    pub document: String,
    // Custom deserialization makes the field required while permitting JSON null.
    #[serde(deserialize_with = "Option::<Revision>::deserialize")]
    pub expected_revision: Option<Revision>,
}

#[wasm_compat]
pub async fn evaluate_conditional(
    state: State<AppState>,
    path: Path<EvaluatePath>,
    client: Option<Extension<super::ClientId>>,
    lifetime: Option<Extension<crate::worker::FetchLifetime>>,
    headers: HeaderMap,
    Json(request): Json<ConditionalEvaluateRequest>,
) -> Result<Json<EvaluateResponse>, TonkWorkerError> {
    evaluate(
        state,
        path,
        axum::extract::Query(EvaluateQuery {
            transact: true,
            preview: false,
            refuse_key_commands: false,
            expected_revision: Some(request.expected_revision),
        }),
        client,
        lifetime,
        headers,
        Bytes::from(request.document),
    )
    .await
}

fn revision_conflict() -> TonkWorkerError {
    TonkWorkerError::PreconditionFailed(
        "The space changed since preview. Read and preview again before applying.".to_owned(),
    )
}

/// `POST /api/repository/profile:tonk/branch/{branch}/evaluate`
///
/// Profile-side counterpart to [`evaluate`]. The profile is its
/// own repository but lives outside the named-repo namespace, so
/// the route surface is parallel to the repository routes rather
/// than nested under one. Same body / query-string / response
/// contract.
#[wasm_compat]
pub async fn evaluate_profile(
    State(state): State<AppState>,
    Path(path): Path<ProfileEvaluatePath>,
    axum::extract::Query(query): axum::extract::Query<EvaluateQuery>,
    client: Option<Extension<super::ClientId>>,
    lifetime: Option<Extension<crate::worker::FetchLifetime>>,
    _headers: HeaderMap,
    body: Bytes,
) -> Result<Json<EvaluateResponse>, TonkWorkerError> {
    log!("evaluate profile branch={}", path.branch);
    // Same write boundary as `transact_profile`: a sealed guest is bound
    // to its view's {repo, branch} and must not write the profile. A
    // dry run (`transact=false`) commits nothing, so only the committing
    // form is refused.
    if query.transact
        && let Some(Extension(client_id)) = &client
    {
        let bindings = state.read().await.view_bindings.clone();
        if bindings.read().await.contains_key(client_id) {
            return Err(TonkWorkerError::Forbidden(
                "sealed guests may not write the profile branch".into(),
            ));
        }
    }
    let (response, commands) = {
        // Read lock — see [`evaluate`] for why a write lock here serialized every
        // concurrent request behind a commit.
        let tonk_state = state.read().await;
        let tonk_branch = tonk_state.reactor.profile_repository().branch(&path.branch);
        let client = client.as_ref().map(|Extension(id)| id.clone());
        let (response, commands) =
            evaluate_on_branch(&tonk_state, tonk_branch, client, body, query).await?;

        // Same durable-commit gate as [`evaluate`]: pure queries and dry
        // runs leave the head unchanged and announce nothing. The profile
        // routes have no per-endpoint announcement to mirror, so only the
        // cross-cutting local-commit channel is posted.
        if let Some(revision) = &response.0.revision_after
            && response.0.revision_before.as_ref() != Some(revision)
        {
            // Drain the poll the commit scheduled so subscribers get the
            // incremental delta (see the note in [`evaluate`]).
            tonk_state
                .reactor
                .run_scheduled_polls(&tonk_state.operator)
                .await;

            broadcast(
                crate::broadcast::LOCAL_COMMIT_CHANNEL,
                &Notification {
                    branch: path.branch.clone(),
                    revision: revision.clone(),
                },
            );
        }
        (response, commands)
    };

    // Run the commands the commit landed with the empty-repo origin
    // profile commits carry — mirroring `transact_profile`.
    if let Some(effect) = commands {
        let origin = super::CommandOrigin {
            repo: String::new(),
            branch: path.branch,
            client: client.map(|Extension(id)| id),
        };
        super::transact::run_commands_detached(
            state,
            origin,
            Some(super::transact::Pending::Landed(effect)),
            lifetime,
        )
        .await;
    }
    Ok(response)
}

/// Builds the facts recording a seed install, given the version its
/// library commit minted.
///
/// Called once the library has STAGED, so the version it receives is
/// authoritative rather than predicted; the facts it returns commit as
/// the next link of the same batch.
#[cfg_attr(
    not(all(target_arch = "wasm32", target_os = "unknown")),
    allow(dead_code)
)]
pub type SeedRecord<'a> =
    &'a (dyn Fn(&dialog_corpus::history::Version) -> Vec<dialog_corpus::Instruction> + Send + Sync);

/// The transaction an evaluation stages on: one through the branch's
/// stack, which reads every layer and whose publish reports what it
/// landed, or a private handle's own, outside the stack (a conditional
/// evaluation's, which carries no command).
pub(super) enum Staged<'a> {
    /// Through the branch's stack.
    Stack(dialog_repository::StackTransaction<&'a dialog_repository::Branch>),
    /// On a private handle, outside the stack.
    Private(dialog_repository::Transaction<&'a dialog_repository::Branch>),
}

impl Staged<'_> {
    fn assert(self, claim: crate::router::claim::RawClaim) -> Self {
        match self {
            Self::Stack(txn) => Self::Stack(txn.assert(claim)),
            Self::Private(txn) => Self::Private(txn.assert(claim)),
        }
    }

    fn retract(self, claim: crate::router::claim::RawClaim) -> Self {
        match self {
            Self::Stack(txn) => Self::Stack(txn.retract(claim)),
            Self::Private(txn) => Self::Private(txn.retract(claim)),
        }
    }

    /// Write `rows`, rows of the `channel:` entity, into the tick the
    /// transaction's commands land in. A private handle lands no tick,
    /// so it takes none.
    fn on_tick(self, rows: Changes) -> Self {
        match self {
            Self::Stack(txn) => Self::Stack(txn.assert(rows)),
            private => private,
        }
    }
}

impl tonk_schema::query_source::Pending for Staged<'_> {
    fn query(&self) -> dialog_repository::TransactionQuery<'_> {
        match self {
            Self::Stack(txn) => txn.query(),
            Self::Private(txn) => txn.query(),
        }
    }
}

impl tonk_evaluator::evaluate::Staging for Staged<'_> {
    fn stage(self, changes: Changes, dispatched: Changes) -> Self {
        match self {
            Self::Stack(txn) => Self::Stack(txn.stage(changes, dispatched)),
            Self::Private(txn) => Self::Private(txn.stage(changes, dispatched)),
        }
    }
}

/// The facts a seed record asserts, as the claims a transaction takes.
fn record_claims(
    instructions: Vec<dialog_corpus::Instruction>,
) -> impl Iterator<Item = (bool, crate::router::claim::RawClaim)> {
    instructions
        .into_iter()
        .map(|instruction| match instruction {
            dialog_corpus::Instruction::Assert(artifact, _)
            | dialog_corpus::Instruction::AssertThrough(artifact, _) => (
                true,
                crate::router::claim::RawClaim {
                    the: artifact.the,
                    of: artifact.of,
                    is: artifact.is,
                    policy: dialog_corpus::Cardinality::Many,
                },
            ),
            dialog_corpus::Instruction::Retract(artifact) => (
                false,
                crate::router::claim::RawClaim {
                    the: artifact.the,
                    of: artifact.of,
                    is: artifact.is,
                    policy: dialog_corpus::Cardinality::Many,
                },
            ),
        })
}

/// Commit the evaluated transaction, optionally chaining a second commit
/// that names the first's version, then publish the whole chain.
///
/// The two-commit shape is what lets a fact name its own commit. A
/// branch transaction's commit STAGES: the revision is minted, so
/// `batch.version()` is authoritative rather than predicted, but the
/// branch head has not moved and nothing is visible yet. The record
/// commits as the next link, and the single `publish` moves the head to
/// the chain tip — so either both land or neither does, and no reader
/// ever observes a library without the record describing it.
///
/// A chain through the branch's stack answers, beside the revision, the
/// effect of the commands its links landed on `channel:`, which the
/// stack's providers perform as they do a transact's.
#[cfg_attr(
    not(all(target_arch = "wasm32", target_os = "unknown")),
    allow(dead_code)
)]
pub(super) async fn stage_and_publish(
    tonk_state: &crate::worker::TonkState,
    txn: Staged<'_>,
    record: Option<SeedRecord<'_>>,
) -> Result<(dialog_corpus::Revision, Option<Effect>), dialog_repository::CommitError> {
    let env = &tonk_state.operator;
    match txn {
        Staged::Stack(txn) => {
            let batch = txn.commit().perform(env).await?;
            let report = match record {
                None => batch.publish().perform(env).await?,
                Some(record) => {
                    // Authoritative, not predicted: the commit that minted
                    // this version has already happened. It just is not
                    // visible yet.
                    let version = batch.version();
                    let mut next = batch.transaction();
                    for (asserted, claim) in record_claims(record(&version)) {
                        next = if asserted {
                            next.assert(claim)
                        } else {
                            next.retract(claim)
                        };
                    }
                    next.commit()
                        .perform(env)
                        .await?
                        .publish()
                        .perform(env)
                        .await?
                }
            };
            Ok((report.revision().clone(), Some(report.effect())))
        }
        Staged::Private(txn) => {
            let batch = txn.commit().perform(env).await?;
            let Some(record) = record else {
                return Ok((batch.publish().perform(env).await?, None));
            };
            let version = batch.version();
            let mut next = batch.transaction();
            for (asserted, claim) in record_claims(record(&version)) {
                next = if asserted {
                    next.assert(claim)
                } else {
                    next.retract(claim)
                };
            }
            let revision = next
                .commit()
                .perform(env)
                .await?
                .publish()
                .perform(env)
                .await?;
            Ok((revision, None))
        }
    }
}

/// Shared body for [`evaluate`] and [`evaluate_profile`]. Takes a
/// [`crate::reactor::BranchReference`] so the URL extraction is
/// the only difference between the two routes.
///
/// Alongside the response, returns the effect of the commands the
/// committed document landed in the branch's `channel:` layer — `None`
/// for dry runs, pure queries, and documents that carried none. The
/// caller performs it after answering, exactly as `/transact` does.
async fn evaluate_on_branch<'a>(
    tonk_state: &'a crate::worker::TonkState,
    tonk_branch: crate::reactor::BranchReference<'a>,
    client: Option<super::ClientId>,
    body: Bytes,
    query: EvaluateQuery,
) -> Result<(Json<EvaluateResponse>, Option<Effect>), TonkWorkerError> {
    let text = std::str::from_utf8(&body)
        .map_err(|e| TonkWorkerError::Router(format!("body is not valid UTF-8: {e}")))?;
    let env = &tonk_state.operator;
    // A document's commits write through the session's handle, not the
    // reactor's commit, so the once-per-process move of a branch an
    // earlier release wrote runs here: a commit into the earlier layout
    // is refused.
    tonk_branch
        .migrate_once(env)
        .await
        .map_err(|e| TonkWorkerError::Internal(format!("migrating the branch failed: {e}")))?;
    let session = tonk_branch
        .acquire(env)
        .await
        .map_err(|e| TonkWorkerError::NotFound(e.to_string()))?;
    if let Some(expected) = &query.expected_revision {
        let response =
            evaluate_conditional_on(tonk_state, &tonk_branch, &session, text, expected).await?;
        return Ok((Json(response), None));
    }

    // Read through the branch's stack, whose session overlay a document's
    // questions see as a `query` or a `subscribe` does.
    let stack = session.state.stack();
    let document = Notation::check(stack, text, env).await.map_err(refused)?;

    // A document that only asks, and a dry run, take no lock: this is the
    // editor's evaluation at each pause in typing, which must never wait
    // for a writer, nor make one wait.
    if !(query.transact && document.writes()) {
        let revision = session.handle().revision();
        let matches_before = document.ask(stack, env).await;
        let mut matches_after = matches_before.clone();
        let mut commits = Commits::default();
        if query.preview && !query.transact {
            let would = document.preview(stack, env).await.map_err(refused)?;
            (matches_after, commits) = (would.blocks, would.commits);
        }
        let response = EvaluateResponse {
            revision_before: revision.clone(),
            revision_after: revision,
            matches_before,
            matches_after,
            commits,
            diagnostics: document.said(),
        };
        return Ok((Json(response), None));
    }

    // Take turns with the branch's other committers. A sync may still move
    // the head between the read and the publish, and is what the commit
    // checks and stages the document again for.
    let _committing = session.transactor().lock().await;
    let revision_before = session.handle().revision();
    let mut tick = Changes::new();
    if let Some(client) = &client {
        super::command::client_row(&mut tick, client);
    }
    let key = match query.refuse_key_commands {
        true => super::command::key_command_attributes(),
        false => Vec::new(),
    };
    let forbids = |command: &str| key.iter().any(|key| key == command);
    let committed = document.commit(stack, tick, forbids, env).await;
    let committed = committed.map_err(|failed| match failed {
        Failed::Command(_) => TonkWorkerError::KeyCommandUnconfirmed(
            "this document runs a command that changes who may use the space or what it \
             is called; the person confirms it first, so nothing was written"
                .into(),
        ),
        failed => refused(failed),
    })?;
    // Re-poll subscriptions so SSE clients see the new state: the commit
    // went through dialog directly, and the reactor's subscription registry
    // is the worker's responsibility.
    session.poll(env).await;
    let effect = committed.effect;
    let response = EvaluateResponse {
        revision_before,
        revision_after: Some(committed.revision),
        matches_before: committed.before,
        matches_after: committed.after,
        commits: committed.commits,
        diagnostics: committed.said,
    };
    Ok((Json(response), effect))
}

/// Write `text` only where the branch stands at `expected` still, once.
///
/// It runs on a private handle of the same local branch: the cached one may
/// be refreshed by another task while the document is read, and this one
/// never is, so the publish is held to the head that was checked. It is not
/// another replica, account or sync path. It reads durable state alone, and
/// sends no command.
async fn evaluate_conditional_on(
    tonk_state: &crate::worker::TonkState,
    tonk_branch: &crate::reactor::BranchReference<'_>,
    session: &crate::reactor::BranchSession,
    text: &str,
    expected: &Option<Revision>,
) -> Result<EvaluateResponse, TonkWorkerError> {
    let env = &tonk_state.operator;
    if tonk_branch.repository.is_profile() {
        return Err(TonkWorkerError::Router(
            "Conditional evaluation requires a space repository".into(),
        ));
    }
    let missing = |e: &dyn std::fmt::Display| TonkWorkerError::NotFound(e.to_string());
    let space = tonk_state.profile.space(tonk_branch.repository.name());
    let repository = space.load().perform(env).await.map_err(|e| missing(&e))?;
    let branch = repository.branch(tonk_branch.name).open().perform(env);
    let branch = branch.await.map_err(|e| missing(&e))?;

    let _committing = session.transactor().lock().await;
    let run = async {
        if branch.revision() != *expected {
            return Err(Failed::Moved);
        }
        let document = Notation::check(&branch, text, env).await?;
        if document.writes() {
            return document.commit_once(&branch, env).await.map(Ok);
        }
        Ok(Err(document.ask(&branch, env).await))
    };
    let committed = match run.await {
        Ok(Ok(committed)) => committed,
        Ok(Err(matches)) => {
            return Ok(EvaluateResponse {
                revision_before: expected.clone(),
                revision_after: expected.clone(),
                matches_before: matches.clone(),
                matches_after: matches,
                commits: Commits::default(),
                diagnostics: Vec::new(),
            });
        }
        Err(Failed::Moved) => {
            // Never replay an authorized document on a different revision.
            let _ = session.handle().refresh(env).await;
            session.poll(env).await;
            return Err(revision_conflict());
        }
        Err(Failed::Command(_)) => {
            return Err(TonkWorkerError::Forbidden(
                "Conditional builds accept durable changes only; transient commands are \
                 unavailable"
                    .into(),
            ));
        }
        Err(failed) => return Err(refused(failed)),
    };
    // The private handle published into the same local storage. Refresh the
    // cached one before polling; never repeat a committed write just because
    // delivery to subscriptions cannot be confirmed.
    session.handle().refresh(env).await.map_err(|e| {
        TonkWorkerError::Internal(format!(
            "Conditional write committed but cached-head refresh failed; do not retry: {e}"
        ))
    })?;
    session.poll(env).await;
    Ok(EvaluateResponse {
        revision_before: expected.clone(),
        revision_after: Some(committed.revision),
        matches_before: committed.before,
        matches_after: committed.after,
        commits: committed.commits,
        diagnostics: committed.said,
    })
}

/// Why a document was not run. A fault in it is the author's: a 400 that says
/// every one at its line, and carries the place of the first.
fn refused(failed: Failed) -> TonkWorkerError {
    let message = failed.to_string();
    match failed {
        Failed::Refused(said) => {
            let errors = said.iter().filter(|said| said.severity == Severity::Error);
            let place = |at: tonk_document::Place| lsp_types::Position::new(at.line, at.character);
            let mut ranges = errors.filter_map(|said| said.range);
            let range = ranges.next();
            TonkWorkerError::Analyze {
                code: "E_REFUSED".to_owned(),
                message,
                range: range.map(|at| lsp_types::Range::new(place(at.start), place(at.end))),
            }
        }
        Failed::Command(_) => TonkWorkerError::Forbidden(message),
        Failed::Moved => TonkWorkerError::Conflict(message),
        Failed::Branch(_) => TonkWorkerError::Internal(message),
    }
}

/// What seeding runs: the text of a library, or one already parsed where it
/// lives with its includes inlined (a seed fetched from a URL).
enum Document {
    Text(Bytes),
    Parsed(Syntax),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum EvaluationMode {
    LibrarySeed,
    #[cfg(test)]
    LibrarySeedWithRace,
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
pub(super) type RetractionPlanner<'a> = &'a dyn Fn() -> futures_util::future::LocalBoxFuture<
    'a,
    Result<Vec<crate::router::claim::RawClaim>, TonkWorkerError>,
>;

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
pub(super) type RetractionPlanner<'a> = &'a (
        dyn Fn() -> futures_util::future::BoxFuture<
    'a,
    Result<Vec<crate::router::claim::RawClaim>, TonkWorkerError>,
> + Send
            + Sync
    );

enum Retractions<'a> {
    Fixed(Vec<crate::router::claim::RawClaim>),
    Planned {
        retract: RetractionPlanner<'a>,
        desired: &'a [crate::router::claim::RawClaim],
    },
}

impl Retractions<'_> {
    async fn resolve(&self) -> Result<Vec<crate::router::claim::RawClaim>, TonkWorkerError> {
        match self {
            Self::Fixed(claims) => Ok(claims.clone()),
            Self::Planned { retract, .. } => retract().await,
        }
    }
}

/// Libraries are known mutation documents. Take the writer lock before their
/// first evaluation, sharing the interactive path's commit, refresh and retry.
#[cfg(test)]
pub(super) async fn seed_on_branch<'a>(
    tonk_state: &'a crate::worker::TonkState,
    tonk_branch: crate::reactor::BranchReference<'a>,
    body: String,
) -> Result<SeedResponse, TonkWorkerError> {
    evaluate_on_branch_with(
        tonk_state,
        tonk_branch,
        Document::Text(Bytes::from(body.into_bytes())),
        Retractions::Fixed(Vec::new()),
        None,
        EvaluationMode::LibrarySeed,
    )
    .await
    .map(|(Json(response), _)| response)
}

/// Seed a document already parsed at its own location, with its includes
/// inlined. Take the writer lock before evaluation and share commit/retry
/// behavior with the interactive path.
pub(super) async fn seed_syntax_on_branch<'a>(
    tonk_state: &'a crate::worker::TonkState,
    tonk_branch: crate::reactor::BranchReference<'a>,
    syntax: Syntax,
) -> Result<SeedResponse, TonkWorkerError> {
    evaluate_on_branch_with(
        tonk_state,
        tonk_branch,
        Document::Parsed(syntax),
        Retractions::Fixed(Vec::new()),
        None,
        EvaluationMode::LibrarySeed,
    )
    .await
    .map(|(Json(response), _)| response)
}

/// [`evaluate_on_branch`], with `retract` folded into the same batch the
/// document commits in, and an optional second commit that can name the
/// first's version.
///
/// The profile library's reconciliation is the caller: it withdraws the
/// previous install's claims and installs the new library atomically.
/// Order matters and is fixed here — the retractions seed the
/// transaction, the document follows — because a retract followed by an
/// assert of the same fact KEEPS it, citing what it overrode, while the
/// reverse order cancels.
///
/// `record` is how a seed record names the very commit that installed
/// the library. The document's commit STAGES rather than publishes, so
/// its version is already minted and authoritative when `record` is
/// handed it; the facts it returns are committed as the next link of the
/// same batch, and one publish makes both visible at once. Nothing
/// predicts a version, and no reader ever sees a library without its
/// record.
#[cfg_attr(
    not(all(target_arch = "wasm32", target_os = "unknown")),
    allow(dead_code)
)]
async fn evaluate_on_branch_with<'a>(
    tonk_state: &'a crate::worker::TonkState,
    tonk_branch: crate::reactor::BranchReference<'a>,
    body: Document,
    retract: Retractions<'a>,
    record: Option<SeedRecord<'_>>,
    #[cfg_attr(not(test), allow(unused_variables))] mode: EvaluationMode,
) -> Result<(Json<SeedResponse>, Option<Effect>), TonkWorkerError> {
    let total_start = web_time::Instant::now();
    let evaluation_passes = std::sync::atomic::AtomicUsize::new(0);
    let t_parse = web_time::Instant::now();
    let syntax = match body {
        // Already parsed where it lives, its includes inlined.
        Document::Parsed(syntax) => syntax,
        Document::Text(body) => {
            let text = std::str::from_utf8(&body)
                .map_err(|e| TonkWorkerError::Router(format!("body is not valid UTF-8: {e}")))?;
            // Parsed where the library lives, so it can `!include` the
            // files beside it.
            super::library::parse(text).await?
        }
    };
    let parse_ms = t_parse.elapsed().as_millis();

    let exprs = syntax.expressions.len();
    log!("Evaluating {exprs} expression(s)");

    // The document's commits write through the session's handle, not
    // the reactor's commit, so the once-per-process move of a branch an
    // earlier release wrote runs here: a commit into the earlier layout
    // is refused.
    tonk_branch
        .migrate_once(&tonk_state.operator)
        .await
        .map_err(|e| TonkWorkerError::Internal(format!("migrating the branch failed: {e}")))?;
    let session = tonk_branch
        .acquire(&tonk_state.operator)
        .await
        .map_err(|e| TonkWorkerError::NotFound(e.to_string()))?;

    // Evaluate against the current head. Kept as a closure so the committing
    // path can replay it after a refresh (the evaluated transaction borrows the
    // pre-refresh tree, so a moved head means re-evaluating, not just
    // re-committing). Evaluation is pure over (document, head) and the
    // document's statements are idempotent asserts/retracts, so replay is safe.
    let evaluate_once = || async {
        evaluation_passes.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let branch = session.handle();
        let revision_before = branch.revision();
        // The branch folds its session overlay into every read — the
        // transaction's as-if-committed view included — so the dry-run preview
        // sees the same ephemeral facts a `query`/`subscribe` does with no
        // explicit integrate here, and they never reach the durable write (the
        // overlay is session-only). Match queries resolve stored `db.rule/*`
        // rules automatically via the branch query's layer stack.
        //
        // The transaction comes from the branch's dialog stack and answers
        // the library's reads; the committing path below publishes it.
        let mut txn = Staged::Stack(session.state.stack().transaction());
        let desired = match &retract {
            Retractions::Planned { desired, .. } => *desired,
            Retractions::Fixed(_) => &[],
        };
        let identity = |claim: &crate::router::claim::RawClaim| {
            (claim.the.clone(), claim.of.clone(), claim.is.clone())
        };
        let kept: std::collections::HashSet<_> = desired.iter().map(identity).collect();
        // A claim the plan retracts and the desired manifest asserts again
        // stays as it is: an unchanged definition is no part of the
        // install's delta, so its record and standing are left alone
        // rather than retracted and asserted afresh in one commit.
        for claim in retract.resolve().await? {
            if !kept.contains(&identity(&claim)) {
                txn = txn.retract(claim);
            }
        }
        // A desired claim under a choosing policy owns its cell: every
        // other value the branch holds there is a competitor an earlier
        // install or a stale writer left. Each is retracted, so the cell
        // comes to the desired value alone, whatever a read elects today:
        // a write of a value the cell already holds writes nothing.
        for claim in desired.iter().filter(|claim| claim.policy.elects()) {
            use dialog_corpus::Selector;
            use futures_util::StreamExt as _;

            let competing = |error: &dyn std::fmt::Display| {
                TonkWorkerError::Internal(format!("read competing claims: {error}"))
            };
            let stream = branch
                .claims()
                .select(Selector::new().the(claim.the.clone()).of(claim.of.clone()))
                .perform(&tonk_state.operator)
                .await
                .map_err(|error| competing(&error))?;
            tokio::pin!(stream);
            while let Some(found) = stream.next().await {
                let found = found
                    .map_err(|error| competing(&error))?
                    .to_owned()
                    .map_err(|error| competing(&format!("{error:?}")))?;
                let stale = crate::router::claim::RawClaim {
                    the: found.the,
                    of: found.of,
                    is: found.is,
                    policy: dialog_corpus::Cardinality::Many,
                };
                if !kept.contains(&identity(&stale)) {
                    txn = txn.retract(stale);
                }
            }
        }
        // The library was analyzed in isolation. Seed its complete desired
        // schema into this same transaction before resolving the document
        // against the branch: legacy schemas otherwise validate new views
        // against old fields and prevent the migration from committing.
        for claim in desired {
            txn = txn.assert(claim.clone());
        }
        let t_eval = web_time::Instant::now();
        let evaluated = syntax
            .evaluate(txn)
            .perform(&tonk_state.operator)
            .await
            .map_err(map_evaluate_error)?;
        let eval_ms = t_eval.elapsed().as_millis();
        // Post-evaluation matches: the txn's overlay already reflects every
        // mutation and induce-pass derivation, so this is the same answer a
        // post-commit branch query would give.
        let t_matches = web_time::Instant::now();
        let matches_after = evaluated
            .matches_after(&tonk_state.operator)
            .await
            .map_err(map_evaluate_error)?;
        let matches_ms = t_matches.elapsed().as_millis();
        Ok::<_, TonkWorkerError>((
            evaluated,
            revision_before,
            matches_after,
            eval_ms,
            matches_ms,
        ))
    };

    // Committing path. Serialize on the branch transactor — the same lock the
    // reactor's `Commit::perform` takes for `/transact`. This document's commit
    // is a *dialog* `Transaction::commit()` (it threads the raw transaction
    // through the evaluator), which CASes against the head snapshot but never
    // retries. The lock excludes the common racer — another committer — so those
    // line up here instead of one losing the CAS. A sync is the exception the
    // lock can't cover: it advances the head while holding this lock only for
    // its microsecond cell write, releasing it across its network fetch, so it
    // can still land in our snapshot→publish window. The retry loop below
    // handles that residual case by refreshing and re-evaluating, exactly as
    // `Commit::perform` does for `/transact`.
    let _committing = session.transactor().lock().await;

    // Evaluate under the lock and commit, refreshing and re-evaluating on a
    // `Version mismatch` (a sync landed between our head snapshot and the
    // publish). Each iteration re-evaluates because `Transaction` isn't `Clone`
    // and the commit consumes it — and after a refresh the evaluation must run
    // against the new head anyway. Bounded so a flapping head can't spin.
    const EVALUATE_RETRY_LIMIT: usize = 4;
    let (
        revision_before,
        revision_after,
        matches_after,
        matches_before,
        commits,
        effect,
        eval_ms,
        matches_ms,
        commit_ms,
    ) = {
        let mut attempt = 0;
        loop {
            let (evaluated, revision_before, matches_after, eval_ms, matches_ms) =
                evaluate_once().await?;
            if !evaluated.analysis.analysis.has_statements() {
                return Err(TonkWorkerError::Internal(
                    "library seed must contain mutation statements".to_owned(),
                ));
            }
            // Model an external head advance after the snapshot, bypassing the
            // transactor just as an in-flight sync can. Only compiled in tests.
            #[cfg(test)]
            if mode == EvaluationMode::LibrarySeedWithRace && attempt == 0 {
                use dialog_repository::RepositoryExt as _;

                assert!(
                    !tonk_branch.repository.is_profile(),
                    "the test race hook requires a space, not the profile"
                );
                let name = tonk_branch.repository.name();
                let repository = tonk_state
                    .profile
                    .space(name)
                    .load()
                    .perform(&tonk_state.operator)
                    .await
                    .map_err(|error| {
                        TonkWorkerError::Internal(format!("test race repository: {error}"))
                    })?;
                let external = repository
                    .branch(tonk_branch.name)
                    .open()
                    .perform(&tonk_state.operator)
                    .await
                    .map_err(|error| {
                        TonkWorkerError::Internal(format!("test race branch: {error}"))
                    })?;
                external
                    .transaction()
                    .assert(crate::router::claim::RawClaim {
                        the: "xyz.tonk.test/raced-head".parse().expect("test attribute"),
                        of: "test:evaluate-race".parse().expect("test entity"),
                        is: dialog_corpus::Value::String("advanced".to_owned()),
                        policy: dialog_corpus::Cardinality::Many,
                    })
                    .commit()
                    .perform(&tonk_state.operator)
                    .await
                    .map_err(|e| TonkWorkerError::Internal(format!("test race: {e}")))?
                    .publish()
                    .perform(&tonk_state.operator)
                    .await
                    .map_err(|e| TonkWorkerError::Internal(format!("test race: {e}")))?;
            }
            // Extract what the response needs before the commit consumes the
            // transaction (`Transaction` isn't `Clone`, and `commit()` takes it
            // by value).
            let matches_before = evaluated.matches;
            let commits = evaluated.commits;
            let t_commit = web_time::Instant::now();
            // The evaluated transaction commits as it stands: through the
            // branch's stack, its publish reports what it landed on
            // `channel:` — the document's commands and the ones its rules
            // dispatched — and the report's effect runs the stack's
            // providers over exactly those, as a transact's does. The
            // asking client rides on the tick, a row of `channel:` itself,
            // beside the document's commands. A publish that lost its
            // compare-and-swap lands nothing and is re-evaluated against
            // the new head by the retry arm below.
            let txn = evaluated.txn;
            let outcome = stage_and_publish(tonk_state, txn, record).await;
            match outcome {
                Ok((revision_after, effect)) => {
                    break (
                        revision_before,
                        revision_after,
                        matches_after,
                        matches_before,
                        commits,
                        effect,
                        eval_ms,
                        matches_ms,
                        t_commit.elapsed().as_millis(),
                    );
                }
                Err(e)
                    if e.to_string().contains("Version mismatch")
                        && attempt + 1 < EVALUATE_RETRY_LIMIT =>
                {
                    attempt += 1;
                    log!(
                        "evaluate commit raced a sync (attempt {attempt}); refreshing and retrying"
                    );
                    session
                        .handle()
                        .refresh(&tonk_state.operator)
                        .await
                        .map_err(|e| {
                            map_evaluate_error(EvaluateError::Query(format!("refresh: {e}")))
                        })?;
                }
                Err(e) => {
                    return Err(map_evaluate_error(EvaluateError::Query(format!(
                        "commit: {e}"
                    ))));
                }
            }
        }
    };

    // Re-poll subscriptions so SSE clients see the new state. The chain commits
    // via dialog directly; the reactor's subscription registry is the worker's
    // responsibility.
    let t_poll = web_time::Instant::now();
    session.poll(&tonk_state.operator).await;
    let poll_ms = t_poll.elapsed().as_millis();
    let total_ms = total_start.elapsed().as_millis();
    let passes = evaluation_passes.load(std::sync::atomic::Ordering::Relaxed);
    let timing = format!(
        "evaluate timing: {exprs} exprs | parse {parse_ms}ms | analyze+eval {eval_ms}ms | matches {matches_ms}ms | commit {commit_ms}ms | poll {poll_ms}ms | total {total_ms}ms | passes {passes}"
    );
    log!("{timing}");
    // Tee timing onto a BroadcastChannel so a page (or DevTools listener) can
    // read seed numbers without the SW console — the seed runs background in the
    // SW, so its logs never reach the page console.
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    if let Ok(channel) = web_sys::BroadcastChannel::new("tonk-timing") {
        let _ = channel.post_message(&wasm_bindgen::JsValue::from_str(&timing));
    }

    Ok((
        Json(SeedResponse {
            revision_before,
            revision_after: Some(revision_after),
            matches_before,
            matches_after,
            commits,
        }),
        effect.filter(|effect| !effect.is_empty()),
    ))
}

/// Bridge-callable wrapper around the evaluate pipeline. Runs
/// the same logic as [`evaluate_on_branch`] but accepts plain
/// `String` arguments instead of HTTP-level types so the bridge
/// handler can call it without constructing an axum request.
/// Gated to match its callers: seed installs stage their own commits
/// (see the repository module's `stage_reinstall`), leaving this reachable
/// only from tests and the service worker.
#[cfg(any(all(target_arch = "wasm32", target_os = "unknown"), test))]
pub async fn evaluate_body(
    tonk_state: &crate::worker::TonkState,
    repo: &str,
    branch: &str,
    body: String,
    transact: bool,
) -> Result<EvaluateResponse, TonkWorkerError> {
    let tonk_branch = tonk_state.reactor.repository(repo).branch(branch);
    let query = EvaluateQuery {
        transact,
        ..Default::default()
    };
    let bytes = Bytes::from(body.into_bytes());
    evaluate_on_branch(tonk_state, tonk_branch, None, bytes, query)
        .await
        .map(|(Json(r), _)| r)
}

/// [`evaluate_body`], additionally returning the effect of the commands
/// the committed document landed in the branch's `channel:` layer, the
/// asking `client` on each command's rows. The bridge's
/// evaluate handler uses this so a sealed guest's document reaches the
/// command providers the same way the HTTP `/evaluate` route does;
/// callers that evaluate authored documents with no commands (seeding,
/// joins) keep using [`evaluate_body`].
#[cfg(any(test, all(target_arch = "wasm32", target_os = "unknown")))]
pub async fn evaluate_body_with_commands(
    tonk_state: &crate::worker::TonkState,
    repo: &str,
    branch: &str,
    client: Option<super::ClientId>,
    body: String,
    transact: bool,
) -> Result<(EvaluateResponse, Option<Effect>), TonkWorkerError> {
    let tonk_branch = tonk_state.reactor.repository(repo).branch(branch);
    let query = EvaluateQuery {
        transact,
        ..Default::default()
    };
    let bytes = Bytes::from(body.into_bytes());
    evaluate_on_branch(tonk_state, tonk_branch, client, bytes, query)
        .await
        .map(|(Json(r), effect)| (r, effect))
}

/// [`evaluate_body`], with a second commit that names the first's
/// version.
///
/// How seeds were installed before installs were complete: the document
/// stages, its minted version is handed to `record`, and the facts that
/// come back commit as the next link of the same batch. Seeds now install
/// through the repository module's `stage_reinstall`; tests use this to
/// create spaces the way earlier releases did.
#[cfg(test)]
pub async fn evaluate_body_recording(
    tonk_state: &crate::worker::TonkState,
    repo: &str,
    branch: &str,
    body: String,
    record: SeedRecord<'_>,
) -> Result<SeedResponse, TonkWorkerError> {
    let tonk_branch = tonk_state.reactor.repository(repo).branch(branch);
    evaluate_on_branch_with(
        tonk_state,
        tonk_branch,
        Document::Text(Bytes::from(body.into_bytes())),
        Retractions::Fixed(Vec::new()),
        Some(record),
        EvaluationMode::LibrarySeed,
    )
    .await
    .map(|(Json(r), _)| r)
}

/// [`evaluate_body`], with `retract` folded into the same commit and a
/// `record` naming that commit's version.
///
/// The seed upgrade before ownership was read from the whole install
/// chain: withdraw what the last install asserted, evaluate the whole new
/// library over the space. Tests use it to recreate the spaces it damaged.
#[cfg(test)]
pub async fn evaluate_with_retractions(
    tonk_state: &crate::worker::TonkState,
    repo: &str,
    branch: &str,
    body: String,
    retract: Vec<crate::router::claim::RawClaim>,
    record: SeedRecord<'_>,
) -> Result<SeedResponse, TonkWorkerError> {
    let tonk_branch = tonk_state.reactor.repository(repo).branch(branch);
    evaluate_on_branch_with(
        tonk_state,
        tonk_branch,
        Document::Text(Bytes::from(body.into_bytes())),
        Retractions::Fixed(retract),
        Some(record),
        EvaluationMode::LibrarySeed,
    )
    .await
    .map(|(Json(r), _)| r)
}

/// [`evaluate_profile_body`], with a second commit naming the first's
/// version — the profile branch's counterpart to
/// [`evaluate_body_recording`].
#[cfg_attr(not(test), allow(dead_code))]
pub async fn evaluate_profile_body_recording(
    tonk_state: &crate::worker::TonkState,
    branch: &str,
    body: String,
    record: SeedRecord<'_>,
) -> Result<SeedResponse, TonkWorkerError> {
    let tonk_branch = tonk_state.reactor.profile_repository().branch(branch);
    evaluate_on_branch_with(
        tonk_state,
        tonk_branch,
        Document::Text(Bytes::from(body.into_bytes())),
        Retractions::Fixed(Vec::new()),
        Some(record),
        EvaluationMode::LibrarySeed,
    )
    .await
    .map(|(Json(r), _)| r)
}

/// Profile-library evaluation whose retractions are recomputed for every CAS
/// attempt. A pull can advance profile `main` after the first evaluation;
/// replanning after refresh prevents the retry from publishing an ownership
/// decision made against the stale head.
pub(super) async fn evaluate_profile_with_retraction_plan<'a>(
    tonk_state: &'a crate::worker::TonkState,
    branch: &'a str,
    body: String,
    retract: RetractionPlanner<'a>,
    desired: &'a [crate::router::claim::RawClaim],
    record: SeedRecord<'a>,
) -> Result<SeedResponse, TonkWorkerError> {
    let tonk_branch = tonk_state.reactor.profile_repository().branch(branch);
    evaluate_on_branch_with(
        tonk_state,
        tonk_branch,
        Document::Text(Bytes::from(body.into_bytes())),
        Retractions::Planned { retract, desired },
        Some(record),
        EvaluationMode::LibrarySeed,
    )
    .await
    .map(|(Json(response), _)| response)
}

/// Like [`evaluate_body`], but against the **profile** repository's
/// branch rather than a named repo. Used to seed the standard library
/// onto the profile meta branch at profile creation, so a
/// `<tonk-display>` reading the profile (e.g. the Hub) can resolve the
/// library's concepts and views there. SW-only — its sole caller
/// (`seed_profile_library`) is gated to the service-worker scope.
/// Gated to match its callers: the profile-seeding path now goes through
/// [`evaluate_profile_body_recording`] so the seed record can name the
/// commit that installed it, leaving this reachable only from the
/// service-worker tests.
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
pub async fn evaluate_profile_body(
    tonk_state: &crate::worker::TonkState,
    branch: &str,
    body: String,
    transact: bool,
) -> Result<EvaluateResponse, TonkWorkerError> {
    let tonk_branch = tonk_state.reactor.profile_repository().branch(branch);
    let query = EvaluateQuery {
        transact,
        ..Default::default()
    };
    let bytes = Bytes::from(body.into_bytes());
    evaluate_on_branch(tonk_state, tonk_branch, None, bytes, query)
        .await
        .map(|(Json(r), _)| r)
}

/// Map shared-evaluator errors onto worker-level HTTP failures.
/// Analyze-time failures are the user's fault (400); query and
/// plan failures are internal (500).
fn map_evaluate_error(error: EvaluateError) -> TonkWorkerError {
    match error {
        EvaluateError::Analyze(analyze_error) => {
            log!("Analyzer rejected document: {analyze_error}");
            // `From<AnalyzeError>` carries `code` and `range`
            // through to the structured response body the
            // editor decodes into a `TonkUiError::Analyze`
            // diagnostic — that's what positions the squiggle.
            TonkWorkerError::from(analyze_error)
        }
        EvaluateError::Query(message) => TonkWorkerError::Internal(message),
        EvaluateError::Plan(message) => {
            TonkWorkerError::Internal(format!("plan failed: {message}"))
        }
    }
}

/// Route-level regression tests for `/evaluate`.
///
/// These drive [`evaluate_body`] — the test wrapper that runs
/// the *same* `evaluate_on_branch` logic the HTTP handler runs,
/// including the commit guard. They guard the two bug classes that
/// escaped to manual browser testing this session: a document of
/// one rule silently not committing, and a rule never firing on a
/// transient instance.
///
/// Runs natively and in the service-worker harness.
#[cfg(test)]
mod tests {
    #[cfg(target_arch = "wasm32")]
    use wasm_bindgen_test::wasm_bindgen_test_configure;
    #[cfg(target_arch = "wasm32")]
    wasm_bindgen_test_configure!(run_in_service_worker);

    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use tower::ServiceExt;

    use super::{EvaluateResponse, evaluate_body};
    use crate::router::AppState;
    #[cfg(target_arch = "wasm32")]
    use crate::router::{RepositoryInfo, api_router_with_state, tests::test_state};

    #[test]
    fn conditional_request_requires_explicit_revision() {
        assert!(
            serde_json::from_str::<super::ConditionalEvaluateRequest>(r#"{"document":"person:"}"#)
                .is_err()
        );
        assert!(
            serde_json::from_str::<super::ConditionalEvaluateRequest>(
                r#"{"document":"person:","expected_revision":null}"#
            )
            .is_ok()
        );
        assert!(
            serde_json::from_str::<super::ConditionalEvaluateRequest>(
                r#"{"document":"person:","expected_revision":"bogus"}"#
            )
            .is_err()
        );
    }

    async fn conditional(
        state: &AppState,
        repo: &str,
        body: &str,
        expected: Option<dialog_repository::Revision>,
    ) -> Result<EvaluateResponse, crate::TonkWorkerError> {
        let tonk = state.read().await;
        super::evaluate_on_branch(
            &tonk,
            tonk.reactor.repository(repo).branch("main"),
            None,
            body.to_owned().into(),
            super::EvaluateQuery {
                transact: true,
                preview: false,
                refuse_key_commands: false,
                expected_revision: Some(expected),
            },
        )
        .await
        .map(|(response, _)| response.0)
    }

    #[dialog_common::test]
    async fn a_preview_answers_what_a_write_would_leave_and_commits_nothing() {
        let (state, repo) = state_with_repo("preview").await;
        let initial = evaluate(&state, &repo, CONCEPTS, true).await.revision_after;
        let (app, _) = crate::router::api_router_from_state(state.clone());
        let document = card("id:previewed", "Previewed", 1);
        let ask = |query: &'static str| {
            let app = app.clone();
            let url = format!("/api/repository/{repo}/branch/main/evaluate?{query}");
            async move {
                let response = app
                    .oneshot(
                        Request::builder()
                            .method("POST")
                            .uri(&url)
                            .header("content-type", "text/plain")
                            .body(Body::from(document))
                            .unwrap(),
                    )
                    .await
                    .unwrap();
                assert_eq!(response.status(), StatusCode::OK);
                let body = http_body_util::BodyExt::collect(response.into_body())
                    .await
                    .unwrap()
                    .to_bytes();
                serde_json::from_slice::<EvaluateResponse>(&body).unwrap()
            }
        };
        let dry = ask("transact=false").await;
        assert_eq!(dry.commits.claims, 0);
        assert!(dry.matches_after[0].results.is_empty());
        let preview = ask("transact=false&preview=true").await;
        assert!(preview.commits.claims > 0, "{preview:?}");
        assert!(preview.matches_before[0].results.is_empty());
        assert_eq!(preview.matches_after[0].results.len(), 1);
        assert_eq!(
            preview.matches_after[0].results[0].text,
            r#"(id:previewed :person/card {:age 1 :name "Previewed"})"#
        );
        assert_eq!(preview.revision_after, initial);
        let read = evaluate(&state, &repo, PEOPLE, false).await;
        assert!(
            read.matches_after[0].results.is_empty(),
            "a preview committed"
        );
        assert_eq!(read.revision_after, initial);
    }

    #[dialog_common::test]
    async fn conditional_http_route_requires_revision_and_returns_precondition_failed() {
        let (state, repo) = state_with_repo("conditional-http").await;
        let initial = evaluate(&state, &repo, CONCEPTS, true).await.revision_after;
        let (app, _) = crate::router::api_router_from_state(state.clone());
        let url = format!("/api/repository/{repo}/branch/main/evaluate/conditional");
        let document = card("id:http", "HTTP", 1);
        for (body, status) in [
            (
                serde_json::json!({"document": document}),
                StatusCode::UNPROCESSABLE_ENTITY,
            ),
            (
                serde_json::json!({"document": document, "expected_revision": initial}),
                StatusCode::OK,
            ),
            (
                serde_json::json!({"document": document, "expected_revision": initial}),
                StatusCode::PRECONDITION_FAILED,
            ),
        ] {
            let response = app
                .clone()
                .oneshot(
                    Request::builder()
                        .method("POST")
                        .uri(&url)
                        .header("content-type", "application/json")
                        .body(Body::from(body.to_string()))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), status);
        }
        assert_eq!(
            evaluate(&state, &repo, PEOPLE, false).await.matches_after[0]
                .results
                .len(),
            1
        );
    }

    #[dialog_common::test]
    async fn conditional_write_commits_once_and_rejects_stale_preview() {
        let (state, repo) = state_with_repo("conditional-write").await;
        let initial = evaluate(&state, &repo, CONCEPTS, true).await;
        let first = &card("id:first", "First", 1);
        let second = &card("id:second", "Second", 2);
        let response = conditional(&state, &repo, first, initial.revision_after.clone())
            .await
            .unwrap();
        assert_eq!(response.revision_before, initial.revision_after);
        assert_ne!(response.revision_before, response.revision_after);
        // The normal cached reader must immediately see this conditional commit.
        let read = evaluate(&state, &repo, PEOPLE, false).await;
        assert_eq!(read.revision_after, response.revision_after);
        assert_eq!(read.matches_after[0].results.len(), 1);
        let error = conditional(&state, &repo, second, initial.revision_after)
            .await
            .unwrap_err();
        assert!(matches!(
            error,
            crate::TonkWorkerError::PreconditionFailed(_)
        ));
        let after = evaluate(&state, &repo, PEOPLE, false).await;
        assert_eq!(after.revision_after, response.revision_after);
        assert_eq!(after.matches_after[0].results.len(), 1);
    }

    #[dialog_common::test]
    async fn conditional_build_rejects_transient_commands_without_committing() {
        let (state, repo) = state_with_repo("conditional-commands").await;
        evaluate(&state, &repo, CONCEPTS, true).await;
        let initial = evaluate(&state, &repo, RULE, true).await.revision_after;
        let error = conditional(
            &state,
            &repo,
            &enter("id:command", "Forbidden", 1),
            initial.clone(),
        )
        .await
        .unwrap_err();
        assert!(matches!(error, crate::TonkWorkerError::Forbidden(_)));
        let read = evaluate(&state, &repo, PEOPLE, false).await;
        assert_eq!(read.revision_after, initial);
        assert!(read.matches_after[0].results.is_empty());
    }

    #[dialog_common::test]
    async fn conditional_competing_writers_have_one_winner() {
        let (state, repo) = state_with_repo("conditional-contenders").await;
        let initial = evaluate(&state, &repo, CONCEPTS, true).await.revision_after;
        let (a, b) = futures_util::future::join(
            conditional(&state, &repo, &card("id:a", "A", 1), initial.clone()),
            conditional(&state, &repo, &card("id:b", "B", 2), initial),
        )
        .await;
        assert_ne!(a.is_ok(), b.is_ok());
        let error = if let Err(error) = a {
            error
        } else {
            b.unwrap_err()
        };
        assert!(matches!(
            error,
            crate::TonkWorkerError::PreconditionFailed(_)
        ));
        assert_eq!(
            evaluate(&state, &repo, PEOPLE, false).await.matches_after[0]
                .results
                .len(),
            1
        );
    }

    /// Create the test repository via `PUT /api/repository/{name}`,
    /// then hand back the wrapped [`AppState`] so tests can call
    /// [`evaluate_body`] against the same `TonkState` the route
    /// would. The reactor only *loads* repositories — it never
    /// creates them — so the repo must exist before the first
    /// `evaluate_body` call acquires a branch on it.
    ///
    /// `label` is only a display name; the repository is created with a
    /// freshly minted identity and mounted at its routing key. Returns
    /// the state plus that key so callers address the repo by identity.
    #[cfg(target_arch = "wasm32")]
    async fn state_with_repo(label: &str) -> (AppState, String) {
        let (app, state, _lsp) = api_router_with_state(test_state().await);
        let response = app
            .oneshot(
                Request::builder()
                    .uri(format!("/api/repository/{label}"))
                    .method("PUT")
                    .header("content-type", "application/json")
                    .body(Body::from("{}"))
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = response.status();
        assert_eq!(
            status,
            StatusCode::CREATED,
            "expected 201 from PUT /api/repository/{label}, got {status}",
        );
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let info: RepositoryInfo = serde_json::from_slice(&body).unwrap();
        (state, info.name)
    }

    #[cfg(not(target_arch = "wasm32"))]
    async fn state_with_repo(label: &str) -> (AppState, String) {
        use crate::router::repository::{
            BranchConfiguration, RepositoryConfiguration, create_repository,
        };
        use tonk_schema::prelude::DidExt;
        let state = crate::router::command::tests::native::test_state().await;
        let repo = create_repository(
            &*state.read().await,
            label,
            &RepositoryConfiguration::default().branch("main", BranchConfiguration::default()),
        )
        .await
        .unwrap()
        .did()
        .repo_key()
        .to_owned();
        (state, repo)
    }

    async fn seed(state: &AppState, repo: &str, body: &str) -> super::SeedResponse {
        let tonk = state.read().await;
        super::seed_on_branch(
            &tonk,
            tonk.reactor.repository(repo).branch("main"),
            body.to_owned(),
        )
        .await
        .unwrap()
    }

    #[dialog_common::test]
    async fn seeded_rules_fire_and_concurrent_seeds_preserve_both_writes() {
        let (state, repo) = state_with_repo("seed-rules").await;
        seed(&state, &repo, SEED).await;
        seed(&state, &repo, SEED_RULE).await;
        let first = "person-entered!:\n  this: did:key:zFirst\n  name: First\n  age: 1\n";
        let second = "person-entered!:\n  this: did:key:zSecond\n  name: Second\n  age: 2\n";
        futures_util::future::join(seed(&state, &repo, first), seed(&state, &repo, second)).await;
        let query = evaluate(&state, &repo, SEEDED, false).await;
        assert_eq!(query.matches_after[0].results.len(), 2);
    }

    #[dialog_common::test]
    async fn library_seed_retries_after_a_head_race() {
        let (state, repo) = state_with_repo("seed-race").await;
        let tonk = state.read().await;
        let planned = std::sync::atomic::AtomicUsize::new(0);
        #[cfg(target_arch = "wasm32")]
        let retractions = || -> futures_util::future::LocalBoxFuture<'_, _> {
            Box::pin(async {
                planned.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                Ok(Vec::new())
            })
        };
        #[cfg(not(target_arch = "wasm32"))]
        let retractions = || -> futures_util::future::BoxFuture<'_, _> {
            Box::pin(async {
                planned.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                Ok(Vec::new())
            })
        };
        let response = super::evaluate_on_branch_with(
            &tonk,
            tonk.reactor.repository(&repo).branch("main"),
            super::Document::Text(SEED.to_owned().into()),
            super::Retractions::Planned {
                retract: &retractions,
                desired: &[],
            },
            None,
            super::EvaluationMode::LibrarySeedWithRace,
        )
        .await
        .unwrap()
        .0
        .0;
        assert!(response.revision_after.is_some());
        assert_eq!(
            planned.load(std::sync::atomic::Ordering::Relaxed),
            2,
            "the retry recomputes its ownership plan against the refreshed head"
        );
        drop(tonk);
        seed(&state, &repo, SEED_RULE).await;
        seed(
            &state,
            &repo,
            "person-entered!:\n  this: did:key:zRaced\n  name: Raced\n  age: 3\n",
        )
        .await;
        assert_eq!(
            evaluate(&state, &repo, SEEDED, false).await.matches_after[0]
                .results
                .len(),
            1
        );
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[dialog_common::test]
    async fn interactive_queries_and_dry_runs_do_not_wait_for_the_writer() {
        let (state, repo) = state_with_repo("lock-free-preview").await;
        evaluate(&state, &repo, CONCEPTS, true).await;
        let tonk = state.read().await;
        let session = tonk
            .reactor
            .repository(&repo)
            .branch("main")
            .acquire(&tonk.operator)
            .await
            .unwrap();
        let _writer = session.transactor().lock().await;
        for (body, transact) in [(PEOPLE, true), (RULE, false)] {
            let response = tokio::time::timeout(
                std::time::Duration::from_secs(5),
                evaluate_body(&tonk, &repo, "main", body.to_owned(), transact),
            )
            .await
            .expect("interactive preview must not wait for the held writer lock")
            .unwrap();
            assert_eq!(response.revision_before, response.revision_after);
            assert_eq!(response.commits.claims, 0);
        }
    }

    /// Run a document through [`evaluate_body`] against the test
    /// state's `main` branch.
    async fn evaluate(
        state: &AppState,
        repo: &str,
        body: &str,
        transact: bool,
    ) -> EvaluateResponse {
        let guard = state.read().await;
        evaluate_body(&guard, repo, "main", body.to_owned(), transact)
            .await
            .unwrap_or_else(|e| panic!("evaluate_body failed: {e}"))
    }

    /// A command a person enters by, and the card of a person.
    const CONCEPTS: &str = "(concept :person/enter :the xyz.tonk.person/enter :as
  {:who entity :name text :age integer})
(concept :person/card :the xyz.tonk.person/card :as {:name text :age integer})";

    /// The rule that a person who entered has a card.
    const RULE: &str = "(rule (_ :person/enter! {:who ?who :name ?name :age ?age})
  (assert (?who :person/card {:name ?name :age ?age})))";

    /// Every card.
    const PEOPLE: &str = "(select (?person :person/card ?card))";

    /// Every person the seeded library knows.
    const SEEDED: &str = "(concept :seeded/name :the xyz.tonk.person/name :as text)
(select (?person :seeded/name ?name))";

    /// The card of `person`, asserted.
    fn card(person: &str, name: &str, age: u8) -> String {
        format!(r#"(assert ({person} :person/card {{:name "{name}" :age {age}}}))"#)
    }

    /// `person` enters.
    fn enter(person: &str, name: &str, age: u8) -> String {
        format!(r#"(:person/enter! {{:who {person} :name "{name}" :age {age}}})"#)
    }

    /// A library as seeds are written until they are converted: the
    /// transient `person-entered` and the durable `person`.
    const SEED: &str = r#"concept!: &person-entered
  transient:
  with:
    name:
      the: xyz.tonk.env/name
      as: text
      cardinality: :one
      description: "name"
    age:
      the: xyz.tonk.env/age
      as: unsigned-integer
      cardinality: :one
      description: "age"

attribute!: &person-name
  description: The person's name
  the: xyz.tonk.person/name
  as: text
  cardinality: :one

attribute!: &person-age
  description: The person's age
  the: xyz.tonk.person/age
  as: unsigned-integer
  cardinality: :one

concept!: &person
  description: "A person"
  with:
    name: person-name
    age: person-age
"#;

    /// The rule person <- person-entered, as its own document.
    const SEED_RULE: &str = r#"rule!:
  assert!: person
  when:
    - assert: person-entered
      where: { this: ?this, name: ?name, age: ?age }
"#;

    /// Regression: a document that is *only* a rule writes, and must
    /// commit. Before
    /// the fix the commit guard checked the wrong condition and
    /// rule-only documents were silently dropped: the rule never
    /// reached the branch.
    #[dialog_common::test]
    async fn it_commits_a_rule_only_document() {
        let (state, repo) = state_with_repo("test-evaluate-rule-only").await;
        let repo = repo.as_str();

        // First document: install the concepts the rule references.
        let concepts = evaluate(&state, repo, CONCEPTS, true).await;
        assert!(
            concepts.commits.claims > 0,
            "concepts document should commit claims",
        );

        // Second document: only the rule.
        let rule = evaluate(&state, repo, RULE, true).await;
        assert!(
            rule.commits.claims > 0,
            "rule-only document must commit; saw {} claims",
            rule.commits.claims,
        );
        assert_ne!(
            rule.revision_after, rule.revision_before,
            "rule-only document must advance the branch revision",
        );
    }

    /// Regression: a rule must fire on a transient concept instance
    /// asserted through notation. Install concepts + rule, assert a
    /// transient `person-entered`, then query the durable `person`
    /// and confirm the rule produced a row. Mirrors the real
    /// `person-entered → person` browser scenario.
    #[dialog_common::test]
    async fn it_fires_a_rule_on_a_transient_instance() {
        let (state, repo) = state_with_repo("test-evaluate-rule-fires").await;
        let repo = repo.as_str();

        evaluate(&state, repo, CONCEPTS, true).await;
        evaluate(&state, repo, RULE, true).await;

        // Assert a transient `person-entered` instance. The write
        // seeds the effects fixpoint that drives the rule.
        let instance = &enter("id:joe", "Tester Joe", 42);
        let asserted = evaluate(&state, repo, instance, true).await;
        assert!(
            asserted.commits.claims > 0,
            "transient instance assertion must commit claims; saw {}",
            asserted.commits.claims,
        );

        // Query the durable `person` — the rule should have landed
        // a row driven by the transient.
        let query = evaluate(&state, repo, PEOPLE, false).await;
        assert_eq!(
            query.matches_after.len(),
            1,
            "expected one query match block for `person:`",
        );
        assert_eq!(
            query.matches_after[0].results.len(),
            1,
            "rule should have produced one durable person row; got {:?}",
            query.matches_after[0].results,
        );
    }

    /// A command comes back in the response, flagged, and is never written
    /// to the branch: whoever draws a result by reading its entity again
    /// (the notebook's `<tonk-display>` for each) would find nothing.
    #[dialog_common::test]
    async fn it_returns_a_command_in_the_response_but_not_the_store() {
        let (state, repo) = state_with_repo("test-evaluate-command-entity").await;
        let repo = repo.as_str();
        evaluate(&state, repo, CONCEPTS, true).await;
        let made = evaluate(&state, repo, &card("id:joe", "Joe", 9), true).await;
        assert!(!made.matches_after[0].results[0].transient);

        let sent = evaluate(&state, repo, &enter("id:ann", "Ann", 8), true).await;
        let [row] = &sent.matches_after[0].results[..] else {
            panic!("the command alone: {sent:?}");
        };
        assert!(row.transient);
        assert_eq!(
            row.text,
            r#"(:person/enter! {:age 8 :name "Ann" :who id:ann})"#
        );
        assert_eq!(sent.matches_after[0].label, "person/enter!");

        let again = evaluate(&state, repo, "(select (?c :person/enter! ?sent))", false).await;
        assert_eq!(again.matches_after[0].results, []);
    }

    /// Somebody changes a view, dislikes it and saves the old text again: it
    /// is stored already, under the newer one, so the page does not change,
    /// and the answer says why, with the form that brings it back.
    #[dialog_common::test]
    async fn it_says_that_a_view_saved_again_is_not_in_force() {
        let (state, repo) = state_with_repo("test-evaluate-not-in-force").await;
        let view = |text: &str| {
            format!(
                r#"(concept :person/row :the xyz.tonk.person.view/row :as {{:html any}})
(view/html (?p :person/row [:p "{text}" ?name]) (?p :person/card {{:name ?name}}))"#
            )
        };
        evaluate(&state, &repo, CONCEPTS, true).await;
        evaluate(&state, &repo, &view("old"), true).await;
        let edited = evaluate(&state, &repo, &view("new"), true).await;
        assert_eq!(edited.diagnostics, []);
        let again = evaluate(&state, &repo, &view("old"), true).await;
        let [said] = &again.diagnostics[..] else {
            panic!("one warning: {:?}", again.diagnostics);
        };
        assert!(said.message.contains("(uninstall rule:"), "{said}");
        assert_eq!(said.range.map(|range| range.start.line), Some(1));
    }

    /// Every fault is named at its line, the place of the first is carried
    /// for an editor, and nothing of the document is written.
    #[dialog_common::test]
    async fn it_refuses_a_document_with_a_fault_whole() {
        let (state, repo) = state_with_repo("test-evaluate-refused").await;
        let before = evaluate(&state, &repo, CONCEPTS, true).await.revision_after;
        let text = format!(
            "{}\n(assert (id:b :person/card 3))\n(select (?p :person/none ?x))",
            card("id:a", "A", 1)
        );
        let tonk = state.read().await;
        let refused = evaluate_body(&tonk, &repo, "main", text, true).await;
        drop(tonk);
        let Err(crate::TonkWorkerError::Analyze { message, range, .. }) = refused else {
            panic!("refused: {refused:?}");
        };
        assert!(
            message.contains("line 2: ") && message.contains("line 3: "),
            "{message}"
        );
        assert_eq!(range.unwrap().start.line, 1);
        let read = evaluate(&state, &repo, PEOPLE, false).await;
        assert_eq!(read.revision_after, before);
        assert_eq!(read.matches_after[0].results, []);
    }

    /// A committed document's commands land in the branch's `channel:`
    /// layer and come back for the post-commit command providers — the
    /// seam the route and the bridge hand to
    /// `router::command::run_commands`, mirroring `/transact`. A
    /// durable document and a dry run land none.
    #[dialog_common::test]
    async fn it_returns_the_commands_a_document_landed() {
        let (state, repo) = state_with_repo("test-evaluate-commands").await;
        let repo = repo.as_str();

        evaluate(&state, repo, CONCEPTS, true).await;

        let guard = state.read().await;
        let instance = enter("id:joe", "Dispatch Joe", 9);
        let (_, commands) =
            super::evaluate_body_with_commands(&guard, repo, "main", None, instance.clone(), true)
                .await
                .expect("transient instance evaluates");
        assert!(
            commands.is_some(),
            "a committed transient-concept assertion lands in control: and comes back",
        );

        let durable = card("id:durable", "Durable Joe", 9);
        let (_, commands) =
            super::evaluate_body_with_commands(&guard, repo, "main", None, durable, true)
                .await
                .expect("durable instance evaluates");
        assert!(
            commands.is_none(),
            "a durable-only document lands no command",
        );

        let (_, commands) =
            super::evaluate_body_with_commands(&guard, repo, "main", None, instance, false)
                .await
                .expect("dry run evaluates");
        assert!(commands.is_none(), "a dry run lands no command");
    }

    /// A pure-query document must not advance the branch even with
    /// `transact=true`: nothing is written, so `commits.claims` is
    /// zero and the revision is unchanged.
    #[dialog_common::test]
    async fn it_does_not_commit_a_query_only_document() {
        let (state, repo) = state_with_repo("test-evaluate-query-only").await;
        let repo = repo.as_str();

        // Install a concept so the query resolves.
        evaluate(&state, repo, CONCEPTS, true).await;

        let query = evaluate(&state, repo, PEOPLE, true).await;
        assert_eq!(
            query.commits.claims, 0,
            "query-only document must not commit any claims",
        );
        assert_eq!(
            query.revision_after, query.revision_before,
            "query-only document must not advance the branch revision",
        );
    }
}
