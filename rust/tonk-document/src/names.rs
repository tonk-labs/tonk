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
pub(crate) const CONCEPT: &str = "dialog.concept/value";
/// The relation of the fact that says what one is for.
const DESCRIPTION: &str = "dialog.meta/description";
/// The relation of the fact that said, in 0.5, what a name is of.
const REFERENT: &str = "db.name/referent";
/// The relation of the fact that says what the move to this release made of a
/// concept, which tonk-migration writes.
const BECAME: &str = "xyz.tonk.migration/became";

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
        let Some(name) = short(&row.of) else {
            continue;
        };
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

/// The concepts `store` holds under the short name `name`, `todo/title`, as
/// [`concepts`] has them, without reading any other.
pub async fn named<S: Read<E>, E: Reader>(
    store: &S,
    name: &str,
    env: &E,
) -> Result<Vec<Claim>, EvaluationError> {
    let Ok(of) = format!("{name}:").parse::<Entity>() else {
        return Ok(Vec::new());
    };
    let held = facts(store, CONCEPT, of, env).await?;
    let held = held.iter().filter_map(|value| read(&written(name, value)?));
    Ok(held.collect())
}

/// The concepts `store` holds of the relation `relation`, `app.todo/title`, by
/// each short name it has, without reading any other.
pub(crate) async fn related<S: Read<E>, E: Reader>(
    store: &S,
    relation: &str,
    env: &E,
) -> Result<Vec<Claim>, EvaluationError> {
    let (Ok(value), Ok(of), Ok(memory)) = (
        CONCEPT.parse::<Relation>(),
        format!("{relation}:").parse::<Entity>(),
        MEMORY.parse::<Entity>(),
    ) else {
        return Ok(Vec::new());
    };
    let mut claims = Vec::new();
    for held in facts(store, CONCEPT, of, env).await? {
        let names = AttributeQueryAll::new(
            Term::from(value.clone()),
            Term::var("of"),
            Term::Constant(held.clone()),
            Term::var("cause"),
        )
        .with_layer(Term::from(memory.clone()));
        let names = store.read(names, &[], env).await?.rows;
        let names = names.iter().filter_map(|row| short(&row.of));
        claims.extend(names.filter_map(|name| read(&written(name, &held)?)));
    }
    claims.sort_by(|one, other| one.name.cmp(&other.name));
    Ok(claims)
}

/// The short name a concept is kept under as `of`, `todo/title`. It is kept
/// under its relation as well, `app.todo/title:`, which has a dot in its domain
/// where a short name has none.
fn short(of: &Entity) -> Option<&str> {
    let name = of.as_str().strip_suffix(':')?;
    (!name.contains('.')).then_some(name)
}

/// Whether `store` holds a concept of `relation`, `app.todo/title`, whatever
/// it is called there.
pub async fn declares<S: Read<E>, E: Reader>(
    store: &S,
    relation: &str,
    env: &E,
) -> Result<bool, EvaluationError> {
    let Ok(of) = format!("{relation}:").parse::<Entity>() else {
        return Ok(false);
    };
    Ok(!facts(store, CONCEPT, of, env).await?.is_empty())
}

/// The relation of the model a link calls `name`, on the branch `store` is of.
/// A link that a person kept says a short name, `table`, `crm/person`, and may
/// be older than the relations: first what a space of 0.5 called so is meant
/// ([`moved`]), then what the space itself calls so now, then what `library`
/// says is tonk's own. `tonk:table` is what 0.5 called tonk's own `table`, and
/// never what the space calls so. A relation is answered as it is, and so is a
/// name that is two things in the space.
pub async fn linked<S: Read<E>, E: Reader>(
    store: &S,
    library: impl Fn(&str) -> bool,
    name: &str,
    env: &E,
) -> Result<String, EvaluationError> {
    let name = name.strip_prefix(':').unwrap_or(name);
    if name.split_once('/').is_some_and(|(at, _)| at.contains('.')) {
        return Ok(name.to_string());
    }
    if let Some(moved) = moved(store, name, env).await? {
        return Ok(moved);
    }
    if let Some(name) = name.strip_prefix("tonk:") {
        // Said even where it is not there yet, as in `called`.
        return Ok(match name.rsplit_once('/') {
            Some((at, name)) => format!("xyz.tonk.{}/{name}", at.replace('/', ".")),
            None => format!("xyz.tonk/{name}"),
        });
    }
    Ok(called(&concepts(store, env).await?, library, name))
}

/// The relation of the concept that a space of 0.5 called `name`, where its
/// move to this release wrote one. The name is on `id:<name>`, and what became
/// of the concept it says is on that: no name is made up here, since the
/// relation is of the concept's fields.
async fn moved<S: Read<E>, E: Reader>(
    store: &S,
    name: &str,
    env: &E,
) -> Result<Option<String>, EvaluationError> {
    let Ok(named) = format!("id:{name}").parse::<Entity>() else {
        return Ok(None);
    };
    let mut became = BTreeSet::new();
    for concept in facts(store, REFERENT, named, env).await? {
        let Value::Entity(concept) = concept else {
            continue;
        };
        for relation in facts(store, BECAME, concept, env).await? {
            if let Value::String(relation) = relation {
                became.insert(relation);
            }
        }
    }
    let one = became.len() == 1;
    Ok(became.pop_first().filter(|_| one))
}

/// Each value `store` holds of `relation` on `of`.
async fn facts<S: Read<E>, E: Reader>(
    store: &S,
    relation: &str,
    of: Entity,
    env: &E,
) -> Result<Vec<Value>, EvaluationError> {
    let (Ok(relation), Ok(memory)) = (relation.parse::<Relation>(), MEMORY.parse::<Entity>())
    else {
        unreachable!("names that are written here")
    };
    let facts = AttributeQueryAll::new(
        Term::from(relation),
        Term::from(of),
        Term::var("is"),
        Term::var("cause"),
    )
    .with_layer(Term::from(memory));
    let rows = store.read(facts, &[], env).await?.rows;
    Ok(rows.into_iter().map(|row| row.is).collect())
}

/// The relation of what `concepts` or tonk's `library` calls `name`, or `name`
/// where that is two things.
fn called(
    concepts: &BTreeMap<String, Vec<Concept>>,
    library: impl Fn(&str) -> bool,
    name: &str,
) -> String {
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
pub(crate) fn read(text: &str) -> Option<Claim> {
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
pub(crate) fn field(value: &Value, name: &str) -> Option<Value> {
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
    // In the order written, which ranks them. A concept stored before that had
    // a rank holds them as a set.
    if held.is_tuple() || held.is_set() {
        let cases = held.items().map(|case| match case {
            Value::Entity(case) => Some(format!(":{}", case.as_str().strip_suffix(':')?)),
            _ => None,
        });
        return Some(format!(
            "#[{}]",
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
