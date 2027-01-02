//! Evaluate-route wire DTOs: what running a document of Dialog notation
//! answers, for every client of it.

use std::collections::BTreeSet;

use dialog_corpus::Revision;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// What `/evaluate` answers for a document it accepted.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EvaluateResponse {
    /// Revision of the branch before the commit, if any.
    pub revision_before: Option<Revision>,
    /// Revision of the branch after the commit. Equal to
    /// `revision_before` when the document didn't commit.
    pub revision_after: Option<Revision>,
    /// Each form of the document as it stood *before* the commit: the rows
    /// a question answers, or what a write found there.
    pub matches_before: Vec<Match>,
    /// Each form as it stands *after* the commit. For a document that
    /// only asks, and a dry run, this equals `matches_before`.
    pub matches_after: Vec<Match>,
    /// How much was written.
    pub commits: Commits,
    /// What there is to say of the document, such as that a definition it
    /// saved is kept out of force by another. Warnings alone: a document
    /// with an error is refused, and has no answer.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub diagnostics: Vec<Said>,
}

/// What one form of a document answers, or wrote.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Match {
    /// Which form, counted from 0.
    pub form: usize,
    /// What it is of: the relation it names first, `todo/title`.
    pub label: String,
    /// Its rows. A form that writes has one, what it wrote: the fact it
    /// asserts, the command it sends, the definition it makes. Before the
    /// commit it has what the form retracts or puts another value in place
    /// of, and what was there already.
    pub results: Vec<Row>,
    /// Why a question of a sound document has no answer: its read failed,
    /// on a block no remote gave for one, while the other forms were
    /// answered or written. `results` is empty then, and says nothing of
    /// what the branch holds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// One row.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Row {
    /// The row as notation: `(todo:1 :todo/title "Milk")`.
    pub text: String,
    /// The relation the fact is stored under, `app.todo/title`, where `text`
    /// is one fact of a concept. `text` calls it by the name it has in the
    /// document, and what asks for more of the row asks by this.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relation: Option<String>,
    /// A command: it holds for the commit alone, so no read finds it after.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub transient: bool,
    /// What is sent, where a command is: one entry for each, as an entity may
    /// be sent more than one in a form.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sends: Vec<Sends>,
}

/// A command as it reaches whoever runs it. The row's `text` is the form as
/// it was written, in names a space may give to any relation, or as a call of
/// its own syntax: what is about to be done is said by this.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Sends {
    /// The relation it is sent on: `xyz.tonk.member/expel`.
    pub relation: String,
    /// Its members by name: texts, numbers and booleans as they are, an
    /// entity as its text, any other value as notation.
    pub record: Map<String, Value>,
}

/// How much something said of a document matters.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    /// The document is refused for it.
    Error,
    /// The document stands.
    Warning,
}

/// Something said of a document.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Said {
    /// How much it matters.
    pub severity: Severity,
    /// What is said.
    pub message: String,
    /// The form it is said of, counted from 0, where it is of one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub form: Option<usize>,
    /// Where in the text that is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub range: Option<Range>,
}

/// A stretch of a text, as an editor counts it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Range {
    /// Its first character.
    pub start: Place,
    /// Just past its last.
    pub end: Place,
}

/// A place in a text: a line, and a column of UTF-16 units, both from 0.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Place {
    /// The line.
    pub line: u32,
    /// The column.
    pub character: u32,
}

/// How much a document wrote.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Commits {
    /// How many facts and definitions it asserted or retracted.
    pub claims: usize,
    /// The entities it wrote of.
    pub entities: BTreeSet<String>,
}

impl std::fmt::Display for Said {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if let Some(range) = &self.range {
            write!(f, "line {}: ", range.start.line + 1)?;
        }
        f.write_str(&self.message)
    }
}
