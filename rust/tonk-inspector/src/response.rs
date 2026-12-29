//! Engine-free mirror of the worker's `/evaluate` JSON response.
//!
//! The inspector POSTs to the branch's `/evaluate` endpoint and renders the
//! result. It deserializes the response into these local serde types rather than
//! importing `tonk_worker::EvaluateResponse` / `tonk_evaluator::*`, which would
//! link the whole query engine — the very thing the sealed guest avoids. The
//! field shapes match the worker's wire contract
//! (`tonk-worker/src/router/evaluate.rs`); a drift there must be mirrored here.

use serde::Deserialize;

/// The `/evaluate` response body.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct EvaluateResponse {
    /// Branch revision before the commit, if any.
    #[serde(default)]
    pub revision_before: Option<Revision>,
    /// Branch revision after the commit (equals `revision_before` for a dry run).
    #[serde(default)]
    pub revision_after: Option<Revision>,
    /// Per-source-expression query matches before the commit.
    #[serde(default)]
    pub matches_before: Vec<QueryMatchBlock>,
    /// Per-source-expression query matches after the commit.
    #[serde(default)]
    pub matches_after: Vec<QueryMatchBlock>,
    /// What there is to say of a document that was accepted: a view it saved
    /// that another keeps out of force, a command no rule reads.
    #[serde(default)]
    pub diagnostics: Vec<Said>,
}

/// Something said of the document, or of one form of it.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Said {
    /// What is said.
    pub message: String,
    /// Where in the document, counted as an editor counts, from 0.
    #[serde(default)]
    pub range: Option<Range>,
}

/// A stretch of the document. Only where it starts is shown.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Range {
    /// Its first character.
    pub start: Position,
}

/// A place in the document.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Position {
    /// The line, from 0.
    pub line: u32,
}

/// A branch revision. Only the `tree` reference is rendered (a short badge).
///
/// The wire `tree` is a `TreeReference` — a Blake3 hash that serializes as a
/// **byte sequence**, not a string (the typed Rust value's `Display` is the
/// `#<base58>` form, which never reaches the wire). Captured as a raw
/// [`serde_json::Value`] and base58-encoded for the badge in `render`, so the
/// other `Revision` fields (subject/issuer/authority/cause/period/moment) are
/// simply ignored rather than mis-typed. `#[serde(default)]` tolerates a future
/// shape where `tree` is absent.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Revision {
    /// The revision's tree reference, as it arrives on the wire (a byte array).
    #[serde(default)]
    pub tree: serde_json::Value,
}

/// What one form of the document answers, or wrote.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct QueryMatchBlock {
    /// What it is of: the relation a select begins with, `todo/title`.
    pub label: String,
    /// Its rows.
    #[serde(default)]
    pub results: Vec<QueryResult>,
    /// Why it has no answer, where the others have one.
    #[serde(default)]
    pub error: Option<String>,
}

/// One row.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct QueryResult {
    /// The row as notation: `(todo:1 :todo/title "Milk")`.
    pub text: String,
    /// A command: in the response but never written to the branch, so it
    /// cannot be re-read from the store and has to be drawn from `text`.
    #[serde(default)]
    pub transient: bool,
}
