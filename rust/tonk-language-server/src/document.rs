//! What an editor asks of a document: what is wrong in it, what may be
//! written at the cursor, and what the word under it means.

use dialog_notation::live::Reader;
use dialog_notation::phase::Type;
use dialog_notation::{Analyzer, Checked, Error, Severity, Span, check_forms_on, parse_document};
use lsp_types::{
    CompletionItem, CompletionItemKind, CompletionTextEdit, Diagnostic, DiagnosticSeverity,
    Documentation, Hover, HoverContents, MarkupContent, MarkupKind, Position, Range, TextEdit,
};

use crate::cursor::{self, Cursor, Frame};
use crate::env::Opened;
use crate::names::{Known, Names, kind, members, reads};
use crate::words::{CONSTRAINTS, Cell, FORMS, Formula, TYPES, formulas};

/// Who says what a diagnostic says.
const SOURCE: &str = "dialog";

/// What is wrong in `text`, checked form by form against `opened`: a form
/// that does not stand hides nothing of the forms beside it.
///
/// Without a branch only what the reader refuses is said: what a name means
/// is the branch's to say.
pub(crate) async fn diagnostics<O: Opened>(
    analyzer: &Analyzer,
    text: &str,
    opened: Option<&O>,
) -> Vec<Diagnostic> {
    let Some(opened) = opened else {
        return said(text, parse_document(text).diagnostics.iter());
    };
    match check(analyzer, text, opened.branch(), opened.env()).await {
        Ok(checked) => {
            let mut told = Vec::new();
            for said in checked.diagnostics() {
                // The check looks for a command's rules in the document
                // alone, and most are on the branch.
                if let Some(command) = &said.unread
                    && reads(opened.branch(), command, opened.env()).await
                {
                    continue;
                }
                told.push(said);
            }
            said(text, told.into_iter())
        }
        // The document may be sound: what its branch says could not be
        // read. What the reader alone refuses is refused all the same.
        Err(error) => {
            let mut found = said(text, parse_document(text).diagnostics.iter());
            found.push(Diagnostic {
                range: whole(text),
                severity: Some(DiagnosticSeverity::WARNING),
                source: Some(SOURCE.into()),
                message: format!("this could not be checked: {error}"),
                ..Diagnostic::default()
            });
            found
        }
    }
}

async fn check<E: Reader>(
    analyzer: &Analyzer,
    text: &str,
    branch: &dialog_repository::Branch,
    env: &E,
) -> Result<Checked, Error> {
    check_forms_on(analyzer, branch, text, env).await
}

/// What dialog's checker says of `text`, as an editor shows it: each where
/// in the text it is, counted in UTF-16 units as the protocol counts.
pub fn checked_diagnostics(text: &str, checked: &Checked) -> Vec<Diagnostic> {
    said(text, checked.diagnostics().iter())
}

fn said<'a>(
    text: &str,
    diagnostics: impl Iterator<Item = &'a dialog_notation::Diagnostic>,
) -> Vec<Diagnostic> {
    let each = diagnostics.map(|said| Diagnostic {
        range: said
            .span
            .map_or_else(|| whole(text), |span| range(text, span)),
        severity: Some(match said.severity() {
            Severity::Error => DiagnosticSeverity::ERROR,
            Severity::Warning => DiagnosticSeverity::WARNING,
        }),
        source: Some(SOURCE.into()),
        message: said.message.clone(),
        ..Diagnostic::default()
    });
    each.collect()
}

/// Where `span` of `text` is, as the protocol counts.
pub fn range(text: &str, span: Span) -> Range {
    Range::new(
        cursor::position(text, span.start),
        cursor::position(text, span.end),
    )
}

/// All of `text`: where something is that says no place of its own.
fn whole(text: &str) -> Range {
    let end = dialog_notation::Point {
        line: u32::MAX,
        column: 0,
    };
    Range::new(Position::default(), cursor::position(text, end))
}

/// One thing that may be written at the cursor. `rank` sorts what a
/// document mostly names before what dialog itself has.
fn item(
    rank: usize,
    label: &str,
    kind: CompletionItemKind,
    detail: impl Into<String>,
    documentation: impl Into<String>,
) -> CompletionItem {
    let documentation = documentation.into();
    CompletionItem {
        label: label.to_string(),
        kind: Some(kind),
        detail: Some(detail.into()),
        documentation: (!documentation.is_empty()).then_some(Documentation::String(documentation)),
        sort_text: Some(format!("{rank}{label}")),
        ..CompletionItem::default()
    }
}

/// What may be written at `position` of `text`.
pub(crate) async fn complete<O: Opened>(
    text: &str,
    position: Position,
    opened: Option<&O>,
) -> Vec<CompletionItem> {
    let Some(cursor) = Cursor::at(text, position) else {
        return Vec::new();
    };
    let mut items = if cursor.prefix.starts_with('?') {
        let variables = cursor::variables(text, &cursor).into_iter();
        variables
            .map(|name| item(0, name, CompletionItemKind::VARIABLE, "variable", ""))
            .collect()
    } else {
        match cursor.frame() {
            Some(frame) if frame.open == '{' && !frame.set => {
                let names = Names::of(text, opened).await;
                in_record(&names, &cursor, frame)
            }
            Some(frame) if frame.open == '(' => {
                let names = Names::of(text, opened).await;
                in_list(&names, &cursor, frame)
            }
            _ => Vec::new(),
        }
    };
    // The client takes a word to end at a `/` or a `:`, so each says itself
    // what it takes the place of: all of the word typed so far.
    let typed = cursor.typed(text);
    for item in &mut items {
        let edit = TextEdit::new(typed, item.label.clone());
        item.text_edit = Some(CompletionTextEdit::Edit(edit));
    }
    items.retain(|item| item.label.starts_with(cursor.prefix));
    items
}

/// What may stand in the list `frame`, by how much of it is written.
fn in_list(names: &Names, cursor: &Cursor<'_>, frame: &Frame<'_>) -> Vec<CompletionItem> {
    let nested = cursor.frames.len() > 1;
    if frame.items.first() == Some(&"concept") {
        return in_concept(frame);
    }
    // The type of an optional member or value: `(option text)`.
    if frame.items == ["option"] && in_type(cursor) {
        return type_words();
    }
    let mut items = Vec::new();
    match frame.items.as_slice() {
        [] => {
            let forms = FORMS.iter().filter(|form| match nested {
                true => form.inside,
                false => form.alone,
            });
            items.extend(forms.map(|form| {
                let documentation = format!("{}\n\n{}", form.detail, form.example);
                item(
                    1,
                    form.name,
                    CompletionItemKind::KEYWORD,
                    "form",
                    documentation,
                )
            }));
            // A command is sent with no subject: `(:todo/create! {…})`.
            // A question sends none.
            if cursor.frames[0].items.first() != Some(&"select") {
                items.extend(commands(names));
            }
            if nested {
                items.extend(relations(names));
            }
        }
        [subject, rest @ ..] if !FORMS.iter().any(|form| form.name == *subject) => {
            // A subject, and then relations and their values by turns.
            if rest.len() % 2 == 0 {
                items.extend(relations(names));
            }
            // What a rule answers: `(_ :todo/create! {…})`.
            if rest.is_empty() && cursor.frames[0].items.first() == Some(&"rule") {
                items.extend(commands(names));
            }
            if rest.is_empty() {
                items.extend(computed());
            }
        }
        _ => {}
    }
    items
}

/// What may follow in a `(concept …)`: `:the`, `:as` and the type.
fn in_concept(frame: &Frame<'_>) -> Vec<CompletionItem> {
    let word = |name, detail| item(0, name, CompletionItemKind::KEYWORD, detail, "");
    match frame.items.last() {
        Some(&":as") => type_words(),
        Some(&":the") => Vec::new(),
        _ => [
            (":the", "the attribute its facts are kept under"),
            (":as", "the type of its value"),
        ]
        .into_iter()
        .filter(|(name, _)| frame.items.len() > 1 && !frame.items.contains(name))
        .map(|(name, detail)| word(name, detail))
        .collect(),
    }
}

/// Whether the cursor is in the type a concept is written with.
fn in_type(cursor: &Cursor<'_>) -> bool {
    let mut frames = cursor.frames.iter();
    frames
        .any(|frame| frame.items.first() == Some(&"concept") && frame.items.last() == Some(&":as"))
}

fn type_words() -> Vec<CompletionItem> {
    TYPES
        .iter()
        .map(|(name, takes)| item(0, name, CompletionItemKind::TYPE_PARAMETER, "type", *takes))
        .collect()
}

fn relations(names: &Names) -> impl Iterator<Item = CompletionItem> {
    names
        .iter()
        .map(|(name, known)| named(&format!(":{name}"), CompletionItemKind::CLASS, known))
}

/// The commands, each by the name it is sent by: `:todo/create!`.
fn commands(names: &Names) -> impl Iterator<Item = CompletionItem> {
    names
        .commands()
        .map(|(name, known)| named(&format!(":{name}!"), CompletionItemKind::EVENT, known))
}

/// The concepts `known`, written as `label`.
fn named(label: &str, icon: CompletionItemKind, known: &[Known]) -> CompletionItem {
    let detail = known.iter().map(kind).collect::<Vec<_>>().join(" or ");
    let said = known.iter().find_map(|known| known.description.clone());
    item(0, label, icon, detail, said.unwrap_or_default())
}

/// What dialog computes, each written after what it reads.
fn computed() -> Vec<CompletionItem> {
    let formulas = formulas().into_iter().map(|formula| {
        let detail = formula.kind;
        item(
            2,
            &formula.name,
            CompletionItemKind::FUNCTION,
            detail,
            formula.usage(),
        )
    });
    let constraints = CONSTRAINTS.iter().map(|(name, detail, example)| {
        let documentation = format!("{detail}\n\n{example}");
        item(
            2,
            name,
            CompletionItemKind::OPERATOR,
            "constraint",
            documentation,
        )
    });
    formulas.chain(constraints).collect()
}

/// What may stand in the record `frame`: a member of the value it is a
/// pattern of, or a cell of the formula it is read or given by.
fn in_record(names: &Names, cursor: &Cursor<'_>, frame: &Frame<'_>) -> Vec<CompletionItem> {
    if frame.items.len() % 2 == 1 {
        return match in_type(cursor) {
            true => type_words(),
            false => Vec::new(),
        };
    }
    let written = cursor::keys(&frame.items);
    let member = |name: &str, detail: &str, documentation: &str| {
        let label = format!(":{name}");
        let kind = CompletionItemKind::FIELD;
        (!written.contains(&name)).then(|| item(0, &label, kind, detail, documentation))
    };
    if let Some(cells) = cells(cursor) {
        return cells
            .iter()
            .filter_map(|cell| member(&cell.name, "", &cell.description))
            .collect();
    }
    let (_, record) = record(names, cursor);
    record
        .iter()
        .flat_map(members)
        .filter_map(|(name, kind)| member(name, &kind, ""))
        .collect()
}

/// The cells the record at the cursor has, where a formula reads or gives
/// it.
fn cells(cursor: &Cursor<'_>) -> Option<Vec<Cell>> {
    let [.., list, _] = cursor.frames.as_slice() else {
        return None;
    };
    if list.open != '(' {
        return None;
    }
    let named = |name: &str| formulas().into_iter().find(|formula| formula.name == name);
    match list.items.as_slice() {
        // `({:text ?x …} text-suffix ?y)`: named only after it.
        [] if cursor.follows == Some("coalesce") => {
            let cell = |name: &str, description: &str| Cell {
                name: name.into(),
                description: description.into(),
            };
            Some(vec![
                cell("value", "What to give where it has a value"),
                cell("default", "What to give where it has none"),
            ])
        }
        [] => named(cursor.follows?)
            .filter(|formula: &Formula| !formula.listed)
            .map(|formula| formula.inputs),
        [_, name] => named(name).map(|formula| formula.outputs),
        _ => None,
    }
}

/// The types the record at the cursor may be of, and the relation it is the
/// value of: more than one where two concepts have the name.
fn record(names: &Names, cursor: &Cursor<'_>) -> (Option<String>, Vec<Type>) {
    // Out of the records it is in, to the list that names the relation.
    let outer = cursor.frames.iter().rposition(|frame| frame.open != '{');
    let Some(outer) = outer.filter(|at| cursor.frames[*at].open == '(') else {
        return (None, Vec::new());
    };
    let Some(relation) = cursor.frames[outer].items.last() else {
        return (None, Vec::new());
    };
    let mut types: Vec<Type> = names
        .named(relation)
        .iter()
        .map(|known| known.claim.value.clone())
        .collect();
    // And back in, a member at a time: `{:due {:at ?x}}`.
    for frame in &cursor.frames[outer + 1..cursor.frames.len() - 1] {
        let Some(member) = frame.items.last().and_then(|key| key.strip_prefix(':')) else {
            return (None, Vec::new());
        };
        types = types
            .into_iter()
            .filter_map(|kind| match kind {
                Type::Record(members) => members
                    .into_iter()
                    .find_map(|(name, field)| (name == member).then_some(field.kind)),
                _ => None,
            })
            .collect();
    }
    (Some((*relation).to_string()), types)
}

/// What the word at `position` of `text` means.
pub(crate) async fn hover<O: Opened>(
    text: &str,
    position: Position,
    opened: Option<&O>,
) -> Option<Hover> {
    let cursor = Cursor::at(text, position)?;
    let word = cursor.word;
    let shown = match word.starts_with(':') {
        true => {
            let names = Names::of(text, opened).await;
            keyword(&names, &cursor)?
        }
        false => dialogs_own(word)?,
    };
    Some(Hover {
        contents: HoverContents::Markup(MarkupContent {
            kind: MarkupKind::Markdown,
            value: shown,
        }),
        range: Some(cursor.range(text)),
    })
}

/// `code`, as Markdown shows a line of dialog.
fn code(code: &str) -> String {
    format!("```dialog\n{code}\n```")
}

/// What a keyword at the cursor means: a cell, a member or a concept.
fn keyword(names: &Names, cursor: &Cursor<'_>) -> Option<String> {
    let name = cursor.word.strip_prefix(':')?;
    let key = cursor
        .frame()
        .is_some_and(|frame| frame.open == '{' && !frame.set && frame.items.len() % 2 == 0);
    if key {
        if let Some(cell) = cells(cursor)
            .into_iter()
            .flatten()
            .find(|cell| cell.name == name)
        {
            return Some(format!("**:{name}**\n\n{}", cell.description));
        }
        let (relation, types) = record(names, cursor);
        let member = types
            .iter()
            .flat_map(members)
            .find_map(|(member, kind)| (member == name).then_some(kind));
        return Some(format!(
            "{}\n\nA member of `{}`.",
            code(&format!(":{name} {}", member?)),
            relation?,
        ));
    }
    let shown = names.named(cursor.word).iter().map(concept);
    let shown = shown.collect::<Vec<_>>().join("\n\n---\n\n");
    (!shown.is_empty()).then_some(shown)
}

/// A concept as a document writes it, and what it is for.
fn concept(known: &Known) -> String {
    let shown = code(&known.claim.spelled().to_string());
    match &known.description {
        Some(said) => format!("{shown}\n\n{said}"),
        None => shown,
    }
}

/// What a word of dialog's own means.
fn dialogs_own(word: &str) -> Option<String> {
    if let Some(form) = FORMS.iter().find(|form| form.name == word) {
        return Some(format!("{}\n\n{}", code(form.example), form.detail));
    }
    if let Some((_, detail, example)) = CONSTRAINTS.iter().find(|(name, ..)| *name == word) {
        return Some(format!("{}\n\n{detail}", code(example)));
    }
    if let Some((_, takes)) = TYPES.iter().find(|(name, _)| *name == word) {
        return Some((*takes).to_owned());
    }
    let formula = formulas()
        .into_iter()
        .find(|formula| formula.name == word)?;
    let cells = formula.inputs.iter().chain(&formula.outputs);
    let cells = cells.map(|cell| format!("- `:{}` {}", cell.name, cell.description));
    Some(format!(
        "{}\n\n{}",
        code(&formula.usage()),
        cells.collect::<Vec<_>>().join("\n")
    ))
}
