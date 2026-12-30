//! The concepts a branch holds, for whoever shows them, completes them, or
//! writes by them.

use std::collections::{BTreeMap, BTreeSet};

use dialog_notation::live::Reader;
use dialog_notation::phase::{Claim, Type};
use dialog_notation::store::Read;
use dialog_notation::{StoredClaim, parse};
use dialog_query::attribute::query::DynamicAttributeQuery;
use dialog_query::attribute::query::all::AttributeQueryAll;
use dialog_query::{Cardinality, Entity, EvaluationError, Relation, Term, Value};
use dialog_repository::MEMORY;

/// The relation of the fact that says what a concept is.
const CONCEPT: &str = "dialog.concept/value";
/// The relation of the fact that says what one is for.
const DESCRIPTION: &str = "dialog.meta/description";

/// A concept.
#[derive(Clone, Debug)]
pub struct Concept {
    /// The form that declares it.
    pub claim: Claim,
    /// What its `@description` says of it.
    pub description: Option<String>,
}

/// The concepts `store` holds, by short name: `todo/title`. A name two peers
/// gave to two concepts has both. A value that is no concept this release
/// reads is left out, as the checker sets it aside.
pub async fn concepts<S: Read<E>, E: Reader>(
    store: &S,
    env: &E,
) -> Result<BTreeMap<String, Vec<Concept>>, EvaluationError> {
    let mut names: BTreeMap<String, Vec<Concept>> = BTreeMap::new();
    let (Ok(value), Ok(described), Ok(memory)) = (
        CONCEPT.parse::<Relation>(),
        DESCRIPTION.parse::<Relation>(),
        MEMORY.parse::<Entity>(),
    ) else {
        unreachable!("three names of dialog's own")
    };
    let concepts = AttributeQueryAll::new(
        Term::from(value),
        Term::var("of"),
        Term::var("is"),
        Term::var("cause"),
    )
    .with_layer(Term::from(memory.clone()));
    let descriptions = DynamicAttributeQuery::new(
        Term::from(described),
        Term::var("of"),
        Term::var("is"),
        Term::var("cause"),
        Some(Cardinality::One),
    )
    .with_layer(Term::from(memory));
    let (concepts, descriptions) = futures_util::join!(
        store.read(concepts, &[], env),
        store.read(descriptions, &[], env),
    );
    let descriptions: BTreeMap<Entity, String> = descriptions?
        .rows
        .into_iter()
        .filter_map(|row| match row.is {
            Value::String(text) => Some((row.of, text)),
            _ => None,
        })
        .collect();
    for row in concepts?.rows {
        // A concept is kept under its relation as well, `app.todo/title:`,
        // which has a dot in its domain where a short name has none.
        let Some(name) = row.of.as_str().strip_suffix(':') else {
            continue;
        };
        if name.contains('.') {
            continue;
        }
        let Some(claim) = written(name, &row.is).and_then(|text| read(&text)) else {
            continue;
        };
        let this = StoredClaim::of(&claim).ok().map(|stored| stored.this);
        let description = this.and_then(|this| descriptions.get(&this).cloned());
        let known = Concept { claim, description };
        names.entry(name.to_string()).or_default().push(known);
    }
    Ok(names)
}

/// Whether `store` holds a concept of `relation`, `app.todo/title`, whatever
/// it is called there.
pub async fn declares<S: Read<E>, E: Reader>(
    store: &S,
    relation: &str,
    env: &E,
) -> Result<bool, EvaluationError> {
    let (Ok(value), Ok(memory), Ok(of)) = (
        CONCEPT.parse::<Relation>(),
        MEMORY.parse::<Entity>(),
        format!("{relation}:").parse::<Entity>(),
    ) else {
        return Ok(false);
    };
    let held = AttributeQueryAll::new(
        Term::from(value),
        Term::from(of),
        Term::var("is"),
        Term::var("cause"),
    )
    .with_layer(Term::from(memory));
    Ok(!store.read(held, &[], env).await?.rows.is_empty())
}

/// The relation of the model a link calls `name`. A link that a person kept
/// says a short name, `table`, `crm/person`, and may be older than the
/// relations: first what the space itself calls so is meant, then what
/// `library` says is tonk's own. A relation is answered as it is, and so is a
/// name that is two things in the space.
pub fn linked(
    concepts: &BTreeMap<String, Vec<Concept>>,
    library: impl Fn(&str) -> bool,
    name: &str,
) -> String {
    let name = name.strip_prefix(':').unwrap_or(name);
    if name.split_once('/').is_some_and(|(at, _)| at.contains('.')) {
        return name.to_string();
    }
    let called = |claim: &Claim| {
        let record = matches!(claim.value, Type::Record(_));
        claim.name == name || record && claim.name.rsplit('/').next() == Some(name)
    };
    let all = concepts.values().flatten().map(|one| &one.claim);
    let all = all.filter(|claim| called(claim));
    let (ours, own): (Vec<_>, Vec<_>) = all.partition(|claim| library(&claim.the));
    let own: BTreeSet<&str> = own.iter().map(|claim| &*claim.the).collect();
    match own.first() {
        Some(one) if own.len() == 1 => return (*one).to_string(),
        Some(_) => return name.to_string(),
        None => {}
    }
    if name.contains('/') {
        return ours.first().map_or(name, |one| &*one.the).to_string();
    }
    // Said even where it is not there yet: a component may be installed, or
    // arrive, while the page is open.
    format!("xyz.tonk/{name}")
}

/// The concept `text` writes.
fn read(text: &str) -> Option<Claim> {
    Claim::read(parse(text).ok()?.first()?).ok()
}

/// The concept stored as `value` under `name`, as a document writes it.
fn written(name: &str, value: &Value) -> Option<String> {
    let Value::Symbol(the) = field(value, "the")? else {
        return None;
    };
    // A collection's is the domain it is kept in, stored with a slash
    // before it.
    let the = the.as_str();
    let the = the.strip_prefix('/').unwrap_or(the);
    let kind = spell(&field(value, "type")?)?;
    Some(format!("(concept :{name} :the {the} :as {kind})"))
}

/// The member `name` of the record `value`.
fn field(value: &Value, name: &str) -> Option<Value> {
    let Value::Composite(value) = value else {
        return None;
    };
    value.first(&Value::String(name.to_string()))
}

/// The type stored as `kind`, as a concept writes it.
fn spell(kind: &Value) -> Option<String> {
    let held = match kind {
        Value::String(word) => return Some(word.clone()),
        Value::Composite(held) => held,
        _ => return None,
    };
    if held.is_set() {
        let cases = held.items().map(|case| match case {
            Value::Entity(case) => Some(format!(":{}", case.as_str().strip_suffix(':')?)),
            _ => None,
        });
        return Some(format!(
            "[{}]",
            cases.collect::<Option<Vec<_>>>()?.join(" ")
        ));
    }
    if let Some(kind) = field(kind, "option") {
        return Some(format!("(option {})", spell(&kind)?));
    }
    if let (Some(Value::String(key)), Some(value)) = (field(kind, "key"), field(kind, "value")) {
        return Some(format!("{{{key} {}}}", spell(&value)?));
    }
    let Value::Composite(members) = field(kind, "record")? else {
        return None;
    };
    let members = members.entries().map(|(name, kind)| match name {
        Value::String(name) => Some(format!(":{name} {}", spell(&kind)?)),
        _ => None,
    });
    Some(format!(
        "{{{}}}",
        members.collect::<Option<Vec<_>>>()?.join(" ")
    ))
}
