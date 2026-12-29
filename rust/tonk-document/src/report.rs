//! What a document is told of: a block for each form, and what there is to
//! say of it. The field shapes are the wire contract of `/evaluate`.

use std::collections::BTreeSet;

use dialog_notation::apply::{Did, DocumentReport};
use dialog_notation::live::LiveError;
use dialog_notation::{Diagnostic, Point, Syntax, Written};
use dialog_query::concept::descriptor::ConceptStatement;
use serde::{Deserialize, Serialize};

/// What one form of a document answers, or wrote.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Block {
    /// Which form, counted from 0.
    pub form: usize,
    /// What it is of: the relation it names first, `todo/title`.
    pub label: String,
    /// Its rows.
    pub results: Vec<Row>,
    /// Why a question has no answer, where the others have theirs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// One row.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Row {
    /// The row as notation: `(todo:1 :todo/title "Milk")`.
    pub text: String,
    /// A command: it holds for the commit alone, so no read finds it after.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub transient: bool,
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

impl Said {
    /// What `diagnostic` says of `text`, `written` of which says where each form is.
    pub(crate) fn of(text: &str, written: &Written, diagnostic: &Diagnostic) -> Said {
        let form = match diagnostic.path.first() {
            Some(dialog_notation::Segment::Item(form)) => Some(*form),
            _ => None,
        };
        let span = diagnostic.place(written);
        Said {
            severity: match diagnostic.severity() {
                dialog_notation::Severity::Error => Severity::Error,
                dialog_notation::Severity::Warning => Severity::Warning,
            },
            message: diagnostic.message.clone(),
            form,
            range: span.map(|span| Range {
                start: place(text, span.start),
                end: place(text, span.end),
            }),
        }
    }
}

/// Where `point` of `text`, which counts characters, is in UTF-16 units.
fn place(text: &str, point: Point) -> Place {
    let line = text.split('\n').nth(point.line as usize).unwrap_or("");
    let before = line.chars().take(point.column as usize);
    Place {
        line: point.line,
        character: before.map(|c| c.len_utf16() as u32).sum(),
    }
}

impl Block {
    /// The block of `form`, the one at `at`, with what it answered.
    pub(crate) fn of(
        at: usize,
        form: &Syntax,
        answered: Option<Result<Vec<Syntax>, LiveError>>,
    ) -> Block {
        let (rows, error) = match answered {
            Some(Ok(rows)) => (rows, None),
            Some(Err(error)) => (Vec::new(), Some(error.to_string())),
            None => (Vec::new(), None),
        };
        let row = |row: Syntax| Row {
            text: row.to_string(),
            transient: false,
        };
        Block {
            form: at,
            label: label(form).unwrap_or_default(),
            results: rows.into_iter().map(row).collect(),
            error,
        }
    }
}

/// The relation `form` names first: what a select asks of, what a fact is of,
/// what a definition defines.
fn label(form: &Syntax) -> Option<String> {
    match form {
        Syntax::Application(head, said) => {
            label(head).or_else(|| said.items.iter().find_map(label))
        }
        form => form.as_label().map(Into::into),
    }
}

/// The rows of `form`, which writes: those that were there before it was
/// applied, and those there are after.
pub(crate) fn rows(form: &Syntax, did: &[Did]) -> (Vec<Row>, Vec<Row>) {
    let row = |text: &Syntax, transient| {
        let text = text.to_string();
        vec![Row { text, transient }]
    };
    let Syntax::Application(head, said) = form else {
        return (Vec::new(), row(form, false));
    };
    if head.as_label().is_some() {
        return (Vec::new(), row(form, true));
    }
    let fact = said.items.first();
    match (&**head, fact) {
        (Syntax::Reference(word), Some(fact)) if word == "assert" => (Vec::new(), row(fact, false)),
        (Syntax::Reference(word), Some(fact)) if word == "retract" || word == "uninstall" => {
            let took = |did: &Did| matches!(did, Did::Retracted(_) | Did::Uninstalled(_));
            match did.iter().any(took) {
                true => (row(fact, false), Vec::new()),
                false => Default::default(),
            }
        }
        _ => (Vec::new(), row(form, false)),
    }
}

/// The commands `report` says were sent.
pub(crate) fn sent(report: &DocumentReport) -> impl Iterator<Item = &ConceptStatement> {
    let did = report.forms.iter().flat_map(|form| &form.did);
    did.filter_map(|did| match did {
        Did::Issued(sent) => Some(sent),
        _ => None,
    })
}

/// The relations of `facts`.
pub(crate) fn relations(facts: &[&ConceptStatement]) -> impl Iterator<Item = String> {
    let facts = facts.iter().flat_map(|sent| &sent.with);
    facts.map(|fact| fact.the.to_string())
}

/// What is said of facts a form retracts and nothing took.
pub(crate) fn untaken(
    text: &str,
    written: &Written,
    report: &DocumentReport,
) -> impl Iterator<Item = Said> {
    let forms = report.forms.iter();
    forms.filter_map(move |form| {
        let message = form.did.iter().find_map(|did| match did {
            Did::NotStored(_) => Some(
                "nothing was retracted: this is not stored here. \
                 If a rule derives it, retract what it is derived from",
            ),
            Did::NotLast(_) => Some(
                "nothing was retracted: another value is the last one. \
                 With `*` on the relation this one is taken all the same",
            ),
            _ => None,
        })?;
        let at = vec![dialog_notation::Segment::Item(form.form)];
        let warned = Diagnostic::warned(None, at, message.into());
        Some(Said::of(text, written, &warned))
    })
}

impl Commits {
    /// How much `report` says was written.
    pub(crate) fn of(report: &DocumentReport) -> Commits {
        let mut commits = Commits::default();
        let mut wrote = |claims: usize, of: &dyn std::fmt::Display| {
            commits.claims += claims;
            commits.entities.insert(of.to_string());
        };
        for did in report.forms.iter().flat_map(|form| &form.did) {
            match did {
                Did::Asserted(facts) | Did::Retracted(facts) | Did::Issued(facts) => {
                    wrote(facts.with.len(), &facts.this)
                }
                Did::Related(meta) => wrote(1, &meta.of),
                Did::Claimed(claim) => wrote(1, &claim.this),
                Did::Installed(_, Some(of)) | Did::Uninstalled(of) => wrote(1, of),
                _ => {}
            }
        }
        commits
    }
}
