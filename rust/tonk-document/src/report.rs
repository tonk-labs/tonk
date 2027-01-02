//! What a document is told of: a block for each form, and what there is to
//! say of it, in the types `/evaluate` answers with.

use std::collections::BTreeMap;

use crate::names;
use dialog_corpus::{Entity, Value};
use dialog_notation::apply::{Did, DocumentReport};
use dialog_notation::live::LiveError;
use dialog_notation::{Checked, Declaration, Diagnostic, Parameters, Point, Syntax, Written};
use dialog_query::Attribution;
use dialog_query::concept::descriptor::ConceptStatement;
use dialog_repository::{Replaced, memory_layer};
use tonk_worker_api::{Commits, Match, Place, Range, Row, Said, Sends, Severity};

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

/// What a document's names are of: the relation of each concept it declares or
/// took from the branch, by the name it uses.
pub(crate) struct Names(BTreeMap<String, String>);

impl Names {
    pub fn of(checked: &Checked) -> Names {
        let taken = checked.taken().iter().filter_map(|taken| {
            let claim = names::read(&taken.claim)?;
            Some((taken.name.clone(), claim.the))
        });
        let declared = checked.declarations().iter().filter_map(|one| match one {
            Declaration::Claim(one) => Some((one.claim.name.clone(), one.claim.the.clone())),
            Declaration::Concept(_) => None,
        });
        Names(taken.chain(declared).collect())
    }

    /// The relation of `row`, where it is one fact of one entity.
    fn relation(&self, row: &Syntax) -> Option<String> {
        let Syntax::Application(of, said) = row else {
            return None;
        };
        // The fact, and after it the layer it is kept in where it says one.
        let [name, _, rest @ ..] = &said.items[..] else {
            return None;
        };
        let alone = rest.is_empty() || rest[0].as_label() == Some("in");
        let name = name.as_label()?.trim_end_matches('*');
        (alone && matches!(**of, Syntax::Constant(_)))
            .then(|| self.0.get(name).cloned())
            .flatten()
    }
}

/// The block of `form`, the one at `at`, with what it answered.
pub(crate) fn matched(
    at: usize,
    form: &Syntax,
    answered: Option<Result<Vec<Syntax>, LiveError>>,
    names: &Names,
) -> Match {
    let (rows, error) = match answered {
        Some(Ok(rows)) => (rows, None),
        Some(Err(error)) => (Vec::new(), Some(error.to_string())),
        None => (Vec::new(), None),
    };
    let row = |row: Syntax| Row {
        text: row.to_string(),
        relation: names.relation(&row),
        transient: false,
        sends: Vec::new(),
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
pub(crate) fn rows(form: &Syntax, did: &[Did], names: &Names) -> (Vec<Row>, Vec<Row>) {
    let sends: Vec<Sends> = did.iter().filter_map(sends).flatten().collect();
    let row = |text: &Syntax| Row {
        text: text.to_string(),
        relation: names.relation(text),
        transient: !sends.is_empty(),
        sends: sends.clone(),
    };
    let Syntax::Application(head, said) = form else {
        return (Vec::new(), vec![row(form)]);
    };
    let written = did.iter().filter_map(|did| match did {
        Did::Asserted(facts) => Some(facts),
        _ => None,
    });
    let taken = did.iter().filter_map(|did| match did {
        Did::Retracted(facts) => Some(facts),
        _ => None,
    });
    let word = match (&**head, said.items.first()) {
        (Syntax::Reference(word), Some(fact)) => Some((word.as_str(), fact)),
        _ => None,
    };
    match word {
        Some(("assert", fact)) => {
            match sends.is_empty() {
                true => (Vec::new(), each(fact, written, names)),
                // A command may be sent as a fact of the entity it is known by.
                false => (Vec::new(), vec![row(fact)]),
            }
        }
        Some(("retract", fact)) => (each(fact, taken, names), Vec::new()),
        Some(("uninstall", fact)) => {
            let took = |did: &Did| matches!(did, Did::Uninstalled(_));
            match did.iter().any(took) {
                true => (vec![row(fact)], Vec::new()),
                false => Default::default(),
            }
        }
        // A form of a syntax the space made says nothing of what it writes.
        _ if sends.is_empty() && (written.clone().chain(taken.clone())).next().is_some() => {
            (each(form, taken, names), each(form, written, names))
        }
        _ => {
            let made = |did: &Did| matches!(did, Did::Installed(..) | Did::Claimed(_));
            let kept = |did: &Did| matches!(did, Did::Stored(..));
            // Stored already as it is written here.
            let was = !did.iter().any(made) && did.iter().any(kept);
            let before = was.then(|| row(form)).into_iter().collect();
            (before, vec![row(form)])
        }
    }
}

/// The rows of `fact`, which was written or taken as `facts`: itself where it
/// says them whole, and else a row for each entity they are of. A value a
/// retraction leaves open is one it does not say, and so is all that a form
/// of the space's own syntax comes to.
fn each<'a>(
    fact: &Syntax,
    facts: impl Iterator<Item = &'a ConceptStatement>,
    names: &Names,
) -> Vec<Row> {
    let row = |text: &Syntax| Row {
        text: text.to_string(),
        relation: names.relation(text),
        transient: false,
        sends: Vec::new(),
    };
    let Syntax::Application(of, said) = fact else {
        return vec![row(fact)];
    };
    let mut facts = facts.peekable();
    if facts.peek().is_none() {
        return Vec::new();
    }
    if said_whole(of) && said.items.iter().all(said_whole) {
        return vec![row(fact)];
    }
    let named = said.items.as_chunks::<2>().0.iter();
    let named = named.map(|pair| &pair[0]);
    let named: Vec<_> = named
        .filter(|name| name.as_label().is_some_and(|name| name != "in"))
        .collect();
    let mut found: BTreeMap<Entity, Vec<Syntax>> = BTreeMap::new();
    for facts in facts {
        let pairs = found.entry(facts.this.clone()).or_default();
        for (at, written) in facts.with.iter().enumerate() {
            let name = match named[..] {
                [one] => one.clone(),
                _ if named.len() == facts.with.len() => named[at].clone(),
                _ => Syntax::Reference(format!(":{}", written.the)),
            };
            pairs.extend([name, Syntax::Constant(written.is.clone())]);
        }
    }
    let found = found.into_iter().map(|(this, items)| {
        let terms = Default::default();
        let this = Syntax::Constant(Value::Entity(this));
        Syntax::Application(Box::new(this), Parameters { items, terms })
    });
    found.map(|fact| row(&fact)).collect()
}

/// Whether `syntax` is a value as it is written, with nothing in it to find.
fn said_whole(syntax: &Syntax) -> bool {
    match syntax {
        Syntax::Constant(_) => true,
        Syntax::Tuple(items) => items.iter().all(said_whole),
        Syntax::Map(members) => members
            .iter()
            // A field's name is read as a reference.
            .all(|(name, value)| {
                (matches!(name, Syntax::Reference(_)) || said_whole(name)) && said_whole(value)
            }),
        _ => false,
    }
}

/// What `did` sent.
fn sends(did: &Did) -> Option<Vec<Sends>> {
    let Did::Issued(command) = did else {
        return None;
    };
    let sent = command.with.iter().map(|fact| Sends {
        relation: fact.the.to_string(),
        record: match &fact.is {
            Value::Composite(record) if !record.is_set() => record
                .entries()
                .map(|(name, value)| (word(name), json(value)))
                .collect(),
            value => [("of".to_string(), json(value.clone()))]
                .into_iter()
                .collect(),
        },
    });
    Some(sent.collect())
}

fn word(name: Value) -> String {
    match name {
        Value::String(name) => name,
        name => Syntax::Constant(name).to_string(),
    }
}

fn json(value: Value) -> serde_json::Value {
    match value {
        Value::String(text) => text.into(),
        Value::Entity(entity) => entity.to_string().into(),
        Value::Boolean(value) => value.into(),
        Value::Float(value) => value.into(),
        value => {
            let text = Syntax::Constant(value).to_string();
            let number = text.parse::<i64>().map(Into::into);
            number.unwrap_or_else(|_| text.into())
        }
    }
}

/// The questions whose answers are what `form` takes from a branch, or puts
/// another value in place of.
///
/// A value added to many takes the place of none. Nor is anything asked where
/// the entity is not written but found.
pub(crate) fn displaces(form: &Syntax) -> Vec<String> {
    let Syntax::Application(head, said) = form else {
        return Vec::new();
    };
    let (Syntax::Reference(word), Some(fact)) = (&**head, said.items.first()) else {
        return Vec::new();
    };
    if word == "retract" {
        return vec![format!("(select {fact})")];
    }
    let Syntax::Application(of, facts) = fact else {
        return Vec::new();
    };
    if word != "assert" || !matches!(**of, Syntax::Constant(_)) {
        return Vec::new();
    }
    let pairs = facts.items.as_chunks::<2>().0.iter();
    let pairs = pairs.map(|pair| (pair[0].to_string(), &pair[1]));
    let (layer, pairs): (Vec<_>, Vec<_>) = pairs.partition(|(relation, _)| relation == ":in");
    let layer = layer.first().map(|(_, layer)| format!(" :in {layer}"));
    let layer = layer.unwrap_or_default();
    let one = pairs.iter().map(|(relation, _)| relation);
    let one = one.filter(|relation| !relation.ends_with(['*', '!']));
    one.map(|relation| format!("(select ({of} {relation} ?held{layer}))"))
        .collect()
}

/// A form that asserts facts of one entity, each of which it names.
struct Asserted<'a> {
    of: &'a Syntax,
    this: &'a Entity,
    /// `:in` and the layer, where the form says one.
    layer: &'a [Syntax],
    facts: Vec<(&'a Syntax, &'a Attribution)>,
}

/// `form` as an [`Asserted`]: `None` where what it writes is not said name by
/// name, as where it is found, or where one name stands for several facts.
fn asserted<'a>(form: &'a Syntax, did: &'a [Did], names: &Names) -> Option<Asserted<'a>> {
    let (Syntax::Application(word, said), [Did::Asserted(facts)]) = (form, did) else {
        return None;
    };
    let (Syntax::Reference(word), [Syntax::Application(of, said)]) = (&**word, &said.items[..])
    else {
        return None;
    };
    if word != "assert" || !matches!(**of, Syntax::Constant(_)) {
        return None;
    }
    let mut layer: &[Syntax] = &[];
    let mut named = Vec::new();
    for pair in said.items.as_chunks::<2>().0 {
        let name = pair[0].as_label()?;
        if name == "in" {
            layer = pair;
            continue;
        }
        let the = names.0.get(name.trim_end_matches('*'))?;
        let mut facts = facts.with.iter();
        named.push((&pair[0], facts.find(|fact| fact.the.as_str() == the)?));
    }
    (named.len() == facts.with.len()).then_some(Asserted {
        of,
        this: &facts.this,
        layer,
        facts: named,
    })
}

/// Whether the commit tells what [`displaces`] asks of `form`
/// ([`Stood::rows`]).
pub(crate) fn is_told(form: &Syntax, did: &[Did], names: &Names) -> bool {
    asserted(form, did, names).is_some()
}

/// What a commit found where its document writes one value: by the layer, the
/// relation and the entity.
pub(crate) struct Stood(BTreeMap<(Entity, String, Entity), Vec<Value>>);

impl Stood {
    pub fn of(replaced: Vec<Replaced>) -> Stood {
        let mut stood = BTreeMap::<_, Vec<Value>>::new();
        for Replaced { layer, fact } in replaced {
            let at = (layer, fact.the.to_string(), fact.of);
            stood.entry(at).or_default().push(fact.is);
        }
        Stood(stood)
    }

    /// The rows of what stood where `form` writes.
    pub fn rows(&self, form: &Syntax, did: &[Did], names: &Names) -> Vec<Row> {
        let Some(form) = asserted(form, did, names) else {
            return Vec::new();
        };
        let mut rows = Vec::new();
        for (name, fact) in &form.facts {
            let layer = fact.layer.clone().unwrap_or_else(memory_layer);
            let at = (layer, fact.the.to_string(), form.this.clone());
            for is in self.0.get(&at).into_iter().flatten() {
                let mut items = vec![(*name).clone(), Syntax::Constant(is.clone())];
                items.extend_from_slice(form.layer);
                let terms = Default::default();
                let of = Box::new(form.of.clone());
                let row = Syntax::Application(of, Parameters { items, terms });
                rows.push(Row {
                    text: row.to_string(),
                    relation: names.relation(&row),
                    transient: false,
                    sends: Vec::new(),
                });
            }
        }
        rows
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
