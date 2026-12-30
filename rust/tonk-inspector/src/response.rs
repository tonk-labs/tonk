//! Engine-free mirror of the worker's `/evaluate` JSON response.
//!
//! The inspector POSTs to the branch's `/evaluate` endpoint and renders the
//! result. It deserializes the response into these local serde types, which hold
//! only what it shows, rather than importing `tonk_worker_api`, whose own
//! dependencies a sealed guest does without. A test holds the two together.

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
    /// The relation it is stored under, `app.todo/title`, which a view is
    /// asked for by: `text` says a name.
    #[serde(default)]
    pub relation: Option<String>,
    /// A command: in the response but never written to the branch, so it
    /// cannot be re-read from the store and has to be drawn from `text`.
    #[serde(default)]
    pub transient: bool,
}

#[cfg(test)]
mod tests {
    #[cfg(target_arch = "wasm32")]
    wasm_bindgen_test::wasm_bindgen_test_configure!(run_in_browser);

    use tonk_worker_api as api;

    /// What the worker answers is read here whole.
    #[dialog_common::test]
    fn it_reads_what_the_worker_answers() {
        let place = |character| api::Place { line: 1, character };
        let sent = api::Match {
            form: 0,
            label: "todo/add!".into(),
            results: vec![api::Row {
                text: "(:todo/add! {:n 1})".into(),
                relation: Some("app.todo/add".into()),
                transient: true,
                sends: Vec::new(),
            }],
            error: None,
        };
        let failed = api::Match {
            form: 1,
            label: "todo/title".into(),
            results: Vec::new(),
            error: Some("unreachable".into()),
        };
        let answer = api::EvaluateResponse {
            revision_before: None,
            revision_after: None,
            matches_before: vec![failed.clone()],
            matches_after: vec![sent, failed],
            commits: api::Commits::default(),
            diagnostics: vec![api::Said {
                severity: api::Severity::Warning,
                message: "not in force".into(),
                form: Some(1),
                range: Some(api::Range {
                    start: place(0),
                    end: place(3),
                }),
            }],
        };
        let wire = serde_json::to_string(&answer).unwrap();
        let read: super::EvaluateResponse = serde_json::from_str(&wire).unwrap();
        assert_eq!(read.matches_after.len(), 2);
        assert_eq!(read.matches_after[0].results[0].text, "(:todo/add! {:n 1})");
        assert!(read.matches_after[0].results[0].transient);
        assert_eq!(read.matches_after[1].error.as_deref(), Some("unreachable"));
        assert_eq!(read.diagnostics[0].range.as_ref().unwrap().start.line, 1);
    }
}
