//! `tonk eval` — read a document of Dialog notation, or several as one
//! commit, run it on the local site, and render the answer.

pub mod joined;

use std::path::PathBuf;

use dialog_corpus::Changes;
use thiserror::Error;
use tonk_document::{Commits, Document, Failed};

use crate::ExitCode;
use crate::data_ops;
use crate::output::{self, EvaluateResponse, Format};
use crate::schema::Schema;
use crate::site::TonkSite;
use joined::{Joined, Unread};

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
    /// A file of the standard library, compiled into this binary: its name,
    /// and what it holds.
    Library(&'static str, &'static str),
}

impl Source {
    /// Human-friendly source label used in
    /// `<source>:<line>:<col>:` diagnostics.
    fn label(&self) -> String {
        match self {
            Source::Inline(_) => "<inline>".to_string(),
            Source::File(path) => path.display().to_string(),
            Source::Stdin => "<stdin>".to_string(),
            Source::Library(name, _) => format!("<standard library>/{name}"),
        }
    }

    /// Read the document text — async because stdin and file IO
    /// both go through tokio.
    async fn read(&self) -> Result<String, EvalError> {
        match self {
            Source::Inline(text) => Ok(text.clone()),
            Source::Library(_, text) => Ok((*text).to_string()),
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
    /// Say what the document would write and answer, and write nothing: the
    /// worker's `transact=false&preview=true`. `commits` says how much it
    /// would write, and `revision_after == revision_before` that it didn't.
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

/// Run `source` on an already-opened [`TonkSite`]. Lets integration tests
/// reuse a single site across many calls without paying the open cost each
/// time.
pub async fn run_against_site(
    site: &TonkSite,
    source: Source,
    options: Options,
) -> Result<Outcome, EvalError> {
    run_documents(site, vec![source], options).await
}

/// Run `sources` as one document in the order given: a later one reads what
/// an earlier one declares, they land in one commit, and one that is refused
/// leaves nothing of any.
pub async fn run_documents(
    site: &TonkSite,
    sources: Vec<Source>,
    options: Options,
) -> Result<Outcome, EvalError> {
    let mut documents = Vec::new();
    for source in sources {
        documents.push((source.label(), source.read().await?));
    }
    if let Some(model) = &options.home {
        // The concept may be declared by the document itself.
        let schema = Schema::read(site).await;
        let mut schema = schema.map_err(|error| EvalError::Io(error.to_string()))?;
        for (_, text) in &documents {
            schema = schema.with(text);
        }
        let home = data_ops::home_document(site, &schema, std::slice::from_ref(model)).await;
        let home = home.map_err(|error| EvalError::Analyze(error.to_string()))?;
        documents.push(("--home".into(), home));
    }
    let joined = Joined::of(&documents)?;

    // One that writes takes the branch's turn before it reads the head it
    // writes over, and holds it until it has published. A question and a dry
    // run read a head as it stands and take no turn.
    let writes = joined.writes && !options.dry_run;
    let branch_failed = |doing: &str, error: &dyn std::fmt::Display| {
        EvalError::Io(format!("{doing} the branch: {error}"))
    };
    let turn = match writes {
        true => Some(
            site.active_turn()
                .await
                .map_err(|error| branch_failed("wait for", &error))?,
        ),
        false => None,
    };
    let session = site
        .branch()
        .await
        .map_err(|error| branch_failed("open", &error))?;
    let stack = session.state.stack();
    let env = &site.operator;
    if turn.is_some() {
        // The handle may have been read before this process held the turn (an
        // earlier pull, the reactor's cache).
        session
            .handle()
            .refresh(env)
            .await
            .map_err(|error| branch_failed("refresh", &error))?;
    }

    let mut attempt: u32 = 0;
    let (response, committed) = loop {
        attempt += 1;
        let refused = |failed: Failed| EvalError::of(failed, &joined);
        let document = Document::check(stack, &joined.text, env).await;
        let document = document.map_err(refused)?;
        let revision = stack.primary().revision();
        if !writes {
            let (blocks, commits) = match document.writes() {
                true => {
                    let preview = document.preview(stack, env).await.map_err(refused)?;
                    (preview.blocks, preview.commits)
                }
                false => (document.ask(stack, env).await, Commits::default()),
            };
            let response = EvaluateResponse {
                revision_before: revision.clone(),
                revision_after: revision,
                matches_before: blocks.clone(),
                matches_after: blocks,
                commits,
                diagnostics: document.said(),
            };
            break (response, false);
        }
        // Under the turn no local writer that queues can move the head. One
        // that doesn't, an older release of this tool say, still can, and more
        // often than the few times `commit` tries by itself.
        match document.commit(stack, Changes::new(), |_| false, env).await {
            Ok(committed) => {
                // The commit went through the stack and not the reactor, which
                // is told that its subscriptions are to be read again.
                stack.schedule_poll();
                let response = EvaluateResponse {
                    revision_before: revision,
                    revision_after: Some(committed.revision),
                    matches_before: committed.before,
                    matches_after: committed.after,
                    commits: committed.commits,
                    diagnostics: committed.said,
                };
                break (response, true);
            }
            Err(Failed::Moved) if attempt < crate::queue::OUTSIDE_ATTEMPTS => {
                tokio::time::sleep(crate::queue::backoff(attempt)).await;
                session
                    .handle()
                    .refresh(env)
                    .await
                    .map_err(|error| branch_failed("refresh", &error))?;
            }
            Err(failed) => return Err(refused(failed)),
        }
    };
    drop(turn);

    for said in &response.diagnostics {
        eprintln!("warning: {}", joined.told(said));
    }
    let stdout = output::render(&response, options.format, options.quiet)
        .map_err(|e| EvalError::Io(format!("output rendering failed: {e}")))?;
    Ok(Outcome {
        stdout,
        response,
        committed,
    })
}

impl EvalError {
    /// Why the documents `joined` weren't run, each fault at its place in the
    /// document it is in.
    fn of(failed: Failed, joined: &Joined) -> EvalError {
        match failed {
            Failed::Refused(faults) => {
                let faults: Vec<_> = faults.iter().map(|fault| joined.told(fault)).collect();
                EvalError::Analyze(faults.join("\n"))
            }
            failed => EvalError::Commit(failed.to_string()),
        }
    }
}

impl From<Unread> for EvalError {
    fn from(unread: Unread) -> EvalError {
        match unread {
            Unread::Parse(faults) => EvalError::Parse(faults),
            Unread::Empty(_) => EvalError::Empty(unread.to_string()),
            Unread::Includes(_) => EvalError::Analyze(unread.to_string()),
        }
    }
}
