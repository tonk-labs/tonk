//! The relations a document may name: those its branch holds a concept of,
//! and those it declares itself.

use std::collections::BTreeMap;
use std::pin::pin;

use dialog_corpus::Selector;
use dialog_notation::live::Reader;
use dialog_notation::phase::{Claim, Type};
use dialog_notation::store::Read;
use dialog_notation::{Segment, StoredClaim, Syntax, parse, parse_document};
use dialog_query::attribute::query::DynamicAttributeQuery;
use dialog_query::attribute::query::all::AttributeQueryAll;
use dialog_query::rule::statement::{on_attr, on_entity, reads_attr};
use dialog_query::{Cardinality, Entity, Relation, Term, Value};
use dialog_repository::{Branch, MEMORY};
use futures_util::StreamExt as _;

use crate::env::Opened;

/// The relation of the fact that says what a concept is.
const CONCEPT: &str = "dialog.concept/value";
/// The relation of the fact that says what one is for.
const DESCRIPTION: &str = "dialog.meta/description";

/// A concept, and what its `@description` says of it. In the document, the
/// comment above it where it has none: a branch keeps no comment.
#[derive(Clone, Debug)]
pub(crate) struct Known {
    pub claim: Claim,
    pub description: Option<String>,
}

/// The concepts known here, by short name: `todo/title`. A name two peers
/// gave to two concepts has both.
#[derive(Debug, Default)]
pub(crate) struct Names(BTreeMap<String, Vec<Known>>);

impl Names {
    /// The concepts `opened`'s branch holds, and over them those `text`
    /// declares: a name a document declares is that declaration's in it.
    pub async fn of<O: Opened>(text: &str, opened: Option<&O>) -> Self {
        let mut names = match opened {
            Some(opened) => stored(opened.branch(), opened.env()).await,
            None => BTreeMap::new(),
        };
        let mut declared: BTreeMap<String, Vec<Known>> = BTreeMap::new();
        let parsed = parse_document(text);
        for (at, form) in parsed.trees.iter().enumerate() {
            let (form, said) = match form {
                Syntax::Said(form, said) => (&**form, said.as_slice()),
                form => (form, &[][..]),
            };
            let Ok(claim) = Claim::read(form) else {
                continue;
            };
            let described = said.iter().filter(|said| said.key == "description");
            let mut described = described.flat_map(|said| &said.values);
            let described = described.find_map(|value| match value {
                Syntax::Constant(Value::String(text)) => Some(text.clone()),
                _ => None,
            });
            let comments = parsed.written.comments(&[Segment::Item(at)]);
            let above: Vec<&str> = comments.iter().map(|comment| comment.said()).collect();
            let above = above.join("\n").trim().to_string();
            let name = bare(&claim.name).to_string();
            declared.entry(name).or_default().push(Known {
                description: described.or_else(|| (!above.is_empty()).then_some(above)),
                claim,
            });
        }
        names.extend(declared);
        Names(names)
    }

    /// What the word `:todo/title` names, whichever channel it says.
    pub fn named(&self, word: &str) -> &[Known] {
        let name = word.strip_prefix(':').map(bare);
        name.and_then(|name| self.0.get(name))
            .map_or(&[], Vec::as_slice)
    }

    /// Every concept, by its short name.
    pub fn iter(&self) -> impl Iterator<Item = (&str, &[Known])> {
        self.0.iter().map(|(name, known)| (&**name, &**known))
    }
}

/// `name` with neither the star nor the `!` a use of it may have.
fn bare(name: &str) -> &str {
    name.trim_end_matches(['*', '!'])
}

/// The type of `known`'s value, as a concept writes it.
pub(crate) fn kind(known: &Known) -> String {
    let form = known.claim.value_form();
    form.map_or_else(|| known.claim.value.form().to_string(), ToString::to_string)
}

/// The members of a record `kind` is, each with its type.
pub(crate) fn members(kind: &Type) -> Vec<(&str, String)> {
    let Type::Record(members) = kind else {
        return Vec::new();
    };
    let each = members.iter().map(|(name, field)| {
        let kind = field.kind.form().to_string();
        let kind = match field.optional {
            true => format!("(option {kind})"),
            false => kind,
        };
        (name.as_str(), kind)
    });
    each.collect()
}

/// The concepts `store` holds. A value that is no concept this release
/// reads is left out, as the checker sets it aside; so is all of it where
/// the store cannot be read, which the diagnostics say.
async fn stored<S: Read<E>, E: Reader>(store: &S, env: &E) -> BTreeMap<String, Vec<Known>> {
    let mut names: BTreeMap<String, Vec<Known>> = BTreeMap::new();
    let (Ok(value), Ok(described), Ok(memory)) = (
        CONCEPT.parse::<Relation>(),
        DESCRIPTION.parse::<Relation>(),
        MEMORY.parse::<Entity>(),
    ) else {
        return names;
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
    let descriptions: BTreeMap<Entity, String> = descriptions
        .into_iter()
        .flat_map(|read| read.rows)
        .filter_map(|row| match row.is {
            Value::String(text) => Some((row.of, text)),
            _ => None,
        })
        .collect();
    for row in concepts.into_iter().flat_map(|read| read.rows) {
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
        let known = Known { claim, description };
        names.entry(name.to_string()).or_default().push(known);
    }
    names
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

/// Whether a rule on `branch` reads the command kept as `attribute`. Where
/// the branch cannot be read, one is taken to: nothing is said of what is
/// not known.
pub(crate) async fn reads<E: Reader>(branch: &Branch, attribute: &str, env: &E) -> bool {
    let on = attribute.parse::<dialog_corpus::Relation>().ok();
    let Some(on) = on.as_ref().and_then(on_entity) else {
        return true;
    };
    for index in [on_attr(), reads_attr()] {
        let rules = Selector::new().the(index).is(Value::Entity(on.clone()));
        let Ok(rules) = branch.claims().select(rules).perform(env).await else {
            return true;
        };
        if pin!(rules).next().await.is_some() {
            return true;
        }
    }
    false
}
