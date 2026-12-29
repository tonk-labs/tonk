//! What a document answered, printed as notation or as JSON.
//!
//! As notation each row stands as the branch holds it, and what there is to
//! say beside the rows is in comments, so the whole reads as notation:
//!
//! ```clojure
//! ; revision-before revision:9f…
//! ; revision-after revision:c2…
//! ; claims 1
//! ; entity todo:1
//! (todo:1 :todo/title "Milk")
//! ```
//!
//! As JSON it is what the worker's `/evaluate` answers, the same type.

mod rows;

use std::fmt::Write as _;

use anyhow::{Context, Result};
use dialog_corpus::Revision;
use serde::Serialize;
pub use tonk_worker_api::{Commits, EvaluateResponse, Match, Row};

pub use rows::{Instance, instances, render_instances};

/// Output format selector.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    /// Rows of notation, with the rest in comments.
    Notation,
    /// The answer as pretty JSON.
    Json,
}

/// `response` as text for stdout. `quiet` leaves the rows out.
pub fn render(response: &EvaluateResponse, format: Format, quiet: bool) -> Result<String> {
    match format {
        Format::Notation => Ok(notation(response, quiet)),
        Format::Json => json(response, quiet),
    }
}

/// Every line of `text` as a comment.
pub fn comment(text: &str) -> String {
    text.lines().map(|line| format!("; {line}\n")).collect()
}

/// The entity of a revision: made of its content, the same on every replica,
/// and what the version history is asked by.
fn revision(revision: &Option<Revision>) -> String {
    let named = revision.as_ref().map(|revision| revision.entity());
    named.map_or("none".into(), |entity| entity.to_string())
}

fn notation(response: &EvaluateResponse, quiet: bool) -> String {
    let mut out = format!(
        "; revision-before {}\n; revision-after {}\n; claims {}\n",
        revision(&response.revision_before),
        revision(&response.revision_after),
        response.commits.claims
    );
    for entity in &response.commits.entities {
        let _ = writeln!(out, "; entity {entity}");
    }
    for block in &response.matches_after {
        if let Some(error) = &block.error {
            out += &comment(&format!("not answered, {}: {error}", block.label));
        }
        for row in block.results.iter().filter(|_| !quiet) {
            out += row.text.trim_end();
            out.push('\n');
        }
    }
    out
}

/// What `--quiet --json` prints.
#[derive(Serialize)]
struct Quiet<'a> {
    revision_before: &'a Option<Revision>,
    revision_after: &'a Option<Revision>,
    commits: &'a Commits,
}

fn json(response: &EvaluateResponse, quiet: bool) -> Result<String> {
    let text = match quiet {
        true => serde_json::to_string_pretty(&Quiet {
            revision_before: &response.revision_before,
            revision_after: &response.revision_after,
            commits: &response.commits,
        }),
        false => serde_json::to_string_pretty(response),
    };
    text.context("the answer can't be written as JSON")
}

#[cfg(test)]
mod tests;
