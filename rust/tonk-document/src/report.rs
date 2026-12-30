//! What a document is told of: a block for each form, and what there is to
//! say of it, in the types `/evaluate` answers with.

use dialog_corpus::Entity;
use dialog_notation::apply::{Did, DocumentReport};
use dialog_notation::live::LiveError;
use dialog_notation::{Diagnostic, Point, Syntax, Written};
use tonk_worker_api::{Commits, Match, Place, Range, Row, Said, Severity};

/// What `diagnostic` says of `text`, `written` of which says where each form is.
pub(crate) fn said(text: &str, written: &Written, diagnostic: &Diagnostic) -> Said {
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

/// Where `point` of `text`, which counts characters, is in UTF-16 units.
fn place(text: &str, point: Point) -> Place {
    let line = text.split('\n').nth(point.line as usize).unwrap_or("");
    let before = line.chars().take(point.column as usize);
    Place {
        line: point.line,
        character: before.map(|c| c.len_utf16() as u32).sum(),
    }
}

/// The block of `form`, the one at `at`, with what it answered.
pub(crate) fn matched(
    at: usize,
    form: &Syntax,
    answered: Option<Result<Vec<Syntax>, LiveError>>,
) -> Match {
    let (rows, error) = match answered {
        Some(Ok(rows)) => (rows, None),
        Some(Err(error)) => (Vec::new(), Some(error.to_string())),
        None => (Vec::new(), None),
    };
    let row = |row: Syntax| Row {
        text: row.to_string(),
        transient: false,
    };
    Match {
        form: at,
        label: label(form).unwrap_or_default(),
        results: rows.into_iter().map(row).collect(),
        error,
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
        (Syntax::Reference(word), Some(fact)) if word == "assert" => {
            // A command may be sent as a fact of the entity it is known by.
            let sent = did.iter().any(|did| matches!(did, Did::Issued(_)));
            (Vec::new(), row(fact, sent))
        }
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

/// The commands `report` says were sent, each by its entity and relation.
pub(crate) fn sent(report: &DocumentReport) -> impl Iterator<Item = (&Entity, &str)> {
    let did = report.forms.iter().flat_map(|form| &form.did);
    let sent = did.filter_map(|did| match did {
        Did::Issued(sent) => Some(sent),
        _ => None,
    });
    sent.flat_map(|sent| {
        let relations = sent.with.iter().map(|fact| fact.the.as_str());
        relations.map(|relation| (&sent.this, relation))
    })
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
        Some(said(text, written, &warned))
    })
}

/// How much `report` says was written.
pub(crate) fn commits(report: &DocumentReport) -> Commits {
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
