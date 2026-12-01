//! `tonk eval` — read a notation document, or several as one commit,
//! evaluate it against the local site, and render the response.

use std::path::PathBuf;

use thiserror::Error;
use tonk_evaluator::evaluate::{CommitSummary, EvaluateError, SyntaxEvaluateExt};
use tonk_notation::{INLINE_LOCATION, Load, Parsed, Syntax, Url, expand, parse_at};

use crate::ExitCode;
use crate::authoring::build_home_recipe;
use crate::output::{self, EvaluateResponse, Format};
use crate::site::TonkSite;

/// Where the document text comes from. Picked by the CLI front
/// end based on `-c`, the positional argument, or piped stdin.
#[derive(Debug, Clone)]
pub enum Source {
    /// Inline string from `-c "<doc>"`.
    Inline(String),
    /// File on disk — the path becomes the diagnostic source
    /// label.
    File(PathBuf),
    /// Piped stdin or `-`. Diagnostics are labelled `<stdin>`.
    Stdin,
    /// The standard library's `core.yaml`, compiled into this binary.
    /// Its includes resolve to the files bundled with it (see
    /// [`tonk_library`]).
    Library(String),
}

impl Source {
    /// Human-friendly source label used in
    /// `<source>:<line>:<col>:` diagnostics.
    fn label(&self) -> String {
        match self {
            Source::Inline(_) => "<inline>".to_string(),
            Source::File(path) => path.display().to_string(),
            Source::Stdin => "<stdin>".to_string(),
            Source::Library(_) => "<standard library>".to_string(),
        }
    }

    /// Where the document lives, for resolving its `!include`s. A
    /// file is its absolute `file:` URI; inline text and stdin have
    /// no location, so they get [`INLINE_LOCATION`] and any include
    /// in them is refused.
    fn location(&self) -> Result<Url, EvalError> {
        match self {
            Source::File(path) => std::path::absolute(path)
                .ok()
                .and_then(|path| Url::from_file_path(path).ok())
                .ok_or_else(|| {
                    EvalError::Io(format!("cannot form a file URI for {}", path.display()))
                }),
            Source::Inline(_) | Source::Stdin => {
                Ok(Url::parse(INLINE_LOCATION).expect("INLINE_LOCATION is a valid URI"))
            }
            Source::Library(_) => Ok(tonk_library::location("core.yaml")),
        }
    }

    /// Read the document text — async because stdin and file IO
    /// both go through tokio.
    async fn read(&self) -> Result<String, EvalError> {
        match self {
            Source::Inline(text) | Source::Library(text) => Ok(text.clone()),
            Source::File(path) => tokio::fs::read_to_string(path)
                .await
                .map_err(|e| EvalError::Io(format!("failed to read {}: {e}", path.display()))),
            Source::Stdin => {
                let bytes = crate::invocation::read_stdin_to_end()
                    .await
                    .map_err(|e| EvalError::Io(format!("failed to read stdin: {e}")))?;
                String::from_utf8(bytes)
                    .map_err(|e| EvalError::Io(format!("failed to read stdin: {e}")))
            }
        }
    }
}

/// Per-invocation knobs for `tonk eval`. Mirrors the CLI's
/// flags so the binary is a thin parser → struct-builder → call
/// shim.
#[derive(Debug, Clone)]
pub struct Options {
    /// Output format selector. Default is notation.
    pub format: Format,
    /// Suppress the matches section and emit only the envelope.
    pub quiet: bool,
    /// Run analysis + queries + planning but drop the transaction
    /// instead of committing. Mirrors the worker's `transact=false`
    /// preview: `commits.claims` is zeroed and `revision_after ==
    /// revision_before`, so the branch is left untouched.
    pub dry_run: bool,
    /// Atomically replace the home with this concept's directory.
    pub home: Option<String>,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            format: Format::Notation,
            quiet: false,
            dry_run: false,
            home: None,
        }
    }
}

/// What `tonk eval` returns once successful — rendered output
/// ready for stdout, plus the structured response in case
/// callers want to inspect it (integration tests do).
#[derive(Debug)]
pub struct Outcome {
    /// Rendered notation/JSON document, ready for stdout.
    pub stdout: String,
    /// Underlying response from [`evaluate::run`].
    pub response: EvaluateResponse,
    /// `true` iff a dialog commit was attempted.
    pub committed: bool,
}

/// Failure modes for [`run_against_site`]. Each maps onto a CLI
/// exit code via [`Self::exit_code`].
#[derive(Debug, Error)]
pub enum EvalError {
    /// Source failed to parse — diagnostics are joined into the
    /// message (`<src>:<line>:<col>: <msg>` per diagnostic).
    #[error("{0}")]
    Parse(String),
    /// Document parsed but produced no expressions.
    #[error("{0}")]
    Empty(String),
    /// Analyzer rejected the document.
    #[error("{0}")]
    Analyze(String),
    /// Plan or commit failed.
    #[error("{0}")]
    Commit(String),
    /// I/O, repo-not-found, or identity failure.
    #[error("{0}")]
    Io(String),
}

impl crate::Coded for EvalError {
    /// CLI exit code for this failure mode.
    fn exit_code(&self) -> ExitCode {
        match self {
            EvalError::Parse(_) | EvalError::Empty(_) => ExitCode::ParseError,
            EvalError::Analyze(_) => ExitCode::AnalyzeError,
            EvalError::Commit(_) => ExitCode::CommitError,
            EvalError::Io(_) => ExitCode::IoError,
        }
    }
}

/// Evaluate `source` against an already-opened [`TonkSite`].
/// Lets integration tests reuse a single site across many
/// `eval` calls without paying the open cost each time.
pub async fn run_against_site(
    site: &TonkSite,
    source: Source,
    options: Options,
) -> Result<Outcome, EvalError> {
    run_documents(site, vec![source], options).await
}

/// Evaluate `sources` in the order given into one transaction and one
/// commit: a later document sees what an earlier one declared, and a
/// rejected document leaves nothing committed. The response covers all
/// of them; `--home` applies after the last.
pub async fn run_documents(
    site: &TonkSite,
    sources: Vec<Source>,
    options: Options,
) -> Result<Outcome, EvalError> {
    let several = sources.len() > 1;
    let mut documents = Vec::new();
    for source in sources {
        documents.push((source.label(), source.location()?, source.read().await?));
    }
    if let Some(model) = &options.home
        && let Some((_, _, text)) = documents.last_mut()
    {
        text.push('\n');
        // Keep validation inside this same analyzed document: an empty query
        // binds no variables and writes nothing, but forces ordinary concept
        // resolution to accept an in-document declaration or reject an
        // unknown name before the transaction can commit the home recipe.
        text.push_str(model);
        text.push_str(":\n\n");
        text.push_str(&build_home_recipe(std::slice::from_ref(model)));
    }

    // Parse every document before reading the branch: a document with a
    // claim may write, so it waits for the branch's turn before it reads
    // the head it will write over, and holds it until it has published.
    // Queries and dry runs read a pinned head and take no turn.
    let mut parsed = Vec::new();
    for (label, location, text) in documents {
        let mut syntax = parse_or_diagnose(&label, location, &text)?;
        let blobs = expand_includes(&label, &mut syntax).await?;
        parsed.push((label, syntax, blobs));
    }
    let claims = parsed.iter().any(|(_, syntax, _)| has_claim(syntax));
    let _turn = if claims && !options.dry_run {
        let name = crate::branches::active_name(site)
            .await
            .map_err(|e| EvalError::Io(format!("acquire branch: {e}")))?;
        Some(
            crate::queue::take(&site.root, &name)
                .await
                .map_err(|e| EvalError::Io(format!("wait for the branch's turn: {e}")))?,
        )
    } else {
        None
    };

    let session = site
        .branch()
        .await
        .map_err(|e| EvalError::Io(format!("acquire branch: {e}")))?;
    let branch = session.handle();

    let mut attempt: u32 = 0;
    let (response, committed) = loop {
        attempt += 1;
        // The handle may have been read before this process held the
        // turn (an earlier pull, the reactor's cache): read the head the
        // last writer left, so this one builds on it.
        if _turn.is_some() {
            branch
                .refresh(&site.operator)
                .await
                .map_err(|e| EvalError::Io(format!("refresh branch: {e}")))?;
        }
        crate::document::mirror_all(site, branch).await;
        let revision_before = branch.revision();
        let mut txn = branch.transaction();
        let mut writes = false;
        let mut transients = dialog_corpus::Changes::new();
        let mut matches_before = Vec::new();
        let mut matches_after = Vec::new();
        let mut commits = CommitSummary::default();
        for (label, syntax, blobs) in &parsed {
            // A parse error names its document at every diagnostic; the
            // others need the name when there is more than one document.
            let named = |error: EvalError| match error {
                EvalError::Analyze(message) if several => {
                    EvalError::Analyze(format!("{label}: {message}"))
                }
                EvalError::Commit(message) if several => {
                    EvalError::Commit(format!("{label}: {message}"))
                }
                other => other,
            };
            let mut evaluated = syntax
                .evaluate(txn)
                .perform(&site.operator)
                .await
                .map_err(|e| named(map_evaluate_error(e)))?;
            for blob in blobs {
                evaluated.txn = crate::blob::describe(evaluated.txn, blob);
            }

            // Compute the post-evaluation match view by re-running the
            // analyzer's queries against the txn overlay. The overlay
            // reflects every applied write plus the induce pass, so this
            // is the same answer a post-commit branch query would give —
            // computed *before* commit so we don't need the branch after
            // the txn is consumed.
            matches_after.extend(
                evaluated
                    .matches_after(&site.operator)
                    .await
                    .map_err(|e| named(map_evaluate_error(e)))?,
            );
            transients.assert(evaluated.dispatched);
            writes |= evaluated.analysis.analysis.has_statements();
            matches_before.extend(evaluated.matches);
            commits.claims += evaluated.commits.claims;
            commits.entities.extend(evaluated.commits.entities);
            txn = evaluated.txn;
        }

        // Commit only a mutating document that wasn't run as a dry
        // run. Pure-query docs and `--dry-run` short-circuit so we
        // don't pay for (or apply) a commit.
        if options.dry_run || !writes {
            // Pure-query or dry-run: drop the transaction. The
            // pre-mutation matches double as "after" because nothing
            // landed. Zero `claims` so the summary reflects what *did*
            // commit (nothing), not what *would* have — same contract
            // the worker's `transact=false` preview honors.
            commits.claims = 0;
            break (
                EvaluateResponse {
                    document_edits: Vec::new(),
                    revision_before: revision_before.clone(),
                    revision_after: revision_before,
                    matches_before: matches_before.clone(),
                    matches_after: matches_before,
                    commits,
                },
                false,
            );
        }

        // The documents were evaluated against the head this transaction
        // opened at, and the response reports what they matched there, so
        // the commit must land on exactly that head. Under the branch's
        // turn no local writer that queues can move it; one that does not
        // (an older CLI, another tool on this replica) still can. Then
        // this evaluates again over the head that won, after a pause, and
        // reports what it matched there.
        #[allow(deprecated)]
        let published = txn.commit().publish().perform(&site.operator).await;
        match published {
            Ok(revision_after) => {
                // Dispatch only after the notation transaction wins its publish race.
                crate::document::adopt_legacy(site, branch)
                    .await
                    .map_err(|error| {
                        EvalError::Commit(format!("notebook conversion after commit: {error}"))
                    })?;
                let document_edits = crate::document::dispatch(site, branch, &transients).await;
                let revision_after = branch.revision().unwrap_or(revision_after);
                // The commit went through the branch handle, outside its
                // stack: schedule the stack's subscriptions, so the
                // reactor's commit contract holds. The CLI opens none, so
                // nothing settles them.
                session.state.stack().schedule_poll();
                break (
                    EvaluateResponse {
                        revision_before,
                        document_edits,
                        revision_after: Some(revision_after),
                        matches_before,
                        matches_after,
                        commits,
                    },
                    true,
                );
            }
            Err(error)
                if _turn.is_some()
                    && attempt < crate::queue::OUTSIDE_ATTEMPTS
                    && crate::queue::lost_race(&error) =>
            {
                tokio::time::sleep(crate::queue::backoff(attempt)).await;
            }
            Err(error) => return Err(EvalError::Io(format!("commit failed: {error}"))),
        }
    };

    let stdout = output::render(&response, options.format, options.quiet)
        .map_err(|e| EvalError::Io(format!("output rendering failed: {e}")))?;

    Ok(Outcome {
        stdout,
        response,
        committed,
    })
}

/// Whether a parsed document asserts anything, so evaluating it may write.
fn has_claim(syntax: &Syntax) -> bool {
    syntax
        .expressions
        .iter()
        .any(|expression| matches!(expression, tonk_notation::Expression::Claim(_)))
}

/// Whether evaluating `sources` may write: any of them parses to a claim.
/// A source that cannot be read or parsed counts as a read; evaluating it
/// reports the error.
pub async fn may_write(sources: &[Source]) -> bool {
    for source in sources {
        let (Ok(location), Ok(text)) = (source.location(), source.read().await) else {
            continue;
        };
        if let Ok(syntax) = parse_or_diagnose(&source.label(), location, &text)
            && has_claim(&syntax)
        {
            return true;
        }
    }
    false
}

/// Replace every `!include` in `syntax` with what it names. Returns the
/// `!include/asset` content, which the caller asserts on its transaction
/// with [`crate::blob::describe`].
async fn expand_includes(
    label: &str,
    syntax: &mut Syntax,
) -> Result<Vec<crate::blob::Included>, EvalError> {
    let files = Files {
        blobs: std::sync::Mutex::default(),
    };
    let unexpanded = expand(syntax, &files).await;
    if !unexpanded.is_empty() {
        return Err(EvalError::Parse(format_diagnostics(label, &unexpanded)));
    }
    Ok(files.blobs.into_inner().unwrap_or_else(|e| e.into_inner()))
}

/// Drive the parser and project diagnostics onto either a clean
/// [`Syntax`] or a parse error formatted for stderr.
fn parse_or_diagnose(source: &str, location: Url, text: &str) -> Result<Syntax, EvalError> {
    let parsed = parse_at(location, text);
    surface_parse_diagnostics(source, parsed)
}

fn surface_parse_diagnostics(source: &str, parsed: Parsed) -> Result<Syntax, EvalError> {
    if !parsed.diagnostics.is_empty() {
        return Err(EvalError::Parse(format_diagnostics(
            source,
            &parsed.diagnostics,
        )));
    }
    parsed
        .syntax
        .ok_or_else(|| EvalError::Empty(format!("{source}: empty document")))
}

fn format_diagnostics(source: &str, diagnostics: &[lsp_types::Diagnostic]) -> String {
    diagnostics
        .iter()
        .map(|d| format_diagnostic(source, d))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Loads `!include`d resources: `file:` URIs from the local
/// filesystem, and the bundled standard library's includes from the
/// binary. An include that names anything else is reported rather than
/// fetched.
///
/// `!include/asset` content is remembered in `blobs` rather than stored:
/// the caller asserts each one on the document's transaction, so its
/// bytes are stored by the commit that refers to them, and a dry run
/// stores nothing.
struct Files {
    blobs: std::sync::Mutex<Vec<crate::blob::Included>>,
}

impl Load for Files {
    async fn load(&self, uri: &Url) -> Result<Vec<u8>, String> {
        match uri.scheme() {
            "file" => {
                let path = uri
                    .to_file_path()
                    .map_err(|()| "not a local file path".to_owned())?;
                tokio::fs::read(&path).await.map_err(|e| e.to_string())
            }
            _ if uri.as_str().starts_with(tonk_library::ROOT) => {
                tonk_library::Bundled.load(uri).await
            }
            scheme => Err(format!(
                "only `file:` resources can be included here, not `{scheme}:`"
            )),
        }
    }

    async fn store(&self, uri: &Url, bytes: Vec<u8>) -> Result<String, String> {
        let path = std::path::PathBuf::from(uri.path());
        let included = crate::blob::Included::new(&path, bytes).map_err(|e| e.to_string())?;
        let reference = included.entity().to_string();
        self.blobs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(included);
        Ok(reference)
    }
}

/// Format an LSP diagnostic as `source:line:col: message`. LSP
/// positions are 0-based; editors and tooling expect 1-based, so
/// we shift before printing.
fn format_diagnostic(source: &str, diagnostic: &lsp_types::Diagnostic) -> String {
    let line = diagnostic.range.start.line.saturating_add(1);
    let col = diagnostic.range.start.character.saturating_add(1);
    format!(
        "{source}:{line}:{col}: {message}",
        message = diagnostic.message
    )
}

fn map_evaluate_error(error: EvaluateError) -> EvalError {
    match error {
        // Tonk just renders to stderr, so flatten back to a
        // string here. The structured `code`/`range` only
        // matters for editor consumers.
        EvaluateError::Analyze(analyze_error) => EvalError::Analyze(analyze_error.to_string()),
        EvaluateError::Plan(message) => EvalError::Commit(format!("plan failed: {message}")),
        EvaluateError::Query(message) => EvalError::Commit(message),
    }
}
