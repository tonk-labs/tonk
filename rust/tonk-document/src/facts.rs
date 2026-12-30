//! What a branch says of an entity that no view draws, for the page to show
//! in the view's place.

use dialog_corpus::{Entity, Value};
use dialog_notation::live::Reader;
use dialog_notation::phase::Claim;
use dialog_notation::store::Read as _;
use dialog_notation::view::shape::Shaped;
use dialog_notation::{Syntax, parse};
use dialog_query::attribute::query::all::AttributeQueryAll;
use dialog_query::{Relation, Term};
use dialog_repository::{MEMORY, Stack};
use serde::Serialize;

use crate::{Document, Failed, names};

/// The name a relation is asked under, so that the branch need not call it by
/// one alone.
const ASKED: &str = ":page/asked";

/// Facts of one entity, as a document writes them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Facts {
    /// They themselves. One that is not there has `_` for its value.
    pub text: String,
    /// What keeps the entity from being drawn. Empty where each relation the
    /// view reads of it holds, and what the view asks of them does not.
    pub lacks: Vec<Lack>,
}

/// A fact that is not there, or is not what its concept says.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Lack {
    /// The line of the text it starts on, from 0.
    pub line: usize,
    /// What is wrong with it.
    pub why: String,
}

/// A relation read of an entity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Asked {
    /// It itself, `app.todo/title`.
    the: String,
    /// The layer it is read in, where it is another than the branch's own.
    layer: Option<String>,
    /// Whether each of its values is read, and not one.
    many: bool,
}

impl Asked {
    /// `the`, of the branch's own facts.
    pub(crate) fn of(the: &str) -> Asked {
        Asked {
            the: the.to_owned(),
            layer: None,
            many: false,
        }
    }

    /// What `premise` reads of the variable `entity`, where a row cannot do
    /// without it: `(app.todo {:of ?this :title (:in {:of (:one …) :at …})})`.
    fn read(premise: &Syntax, entity: &str) -> Option<Asked> {
        let Syntax::Application(domain, read) = premise else {
            return None;
        };
        let Syntax::Reference(domain) = &**domain else {
            return None;
        };
        if read.items.first() != Some(&Syntax::Variable(entity.to_owned())) {
            return None;
        }
        let mut terms = read.terms.iter().filter(|(name, _)| *name != "of");
        let (name, term) = terms.next()?;
        let Syntax::Application(_, layered) = term else {
            return None;
        };
        let layer = match layered.terms.get("at")? {
            Syntax::Constant(Value::Entity(at)) if at.as_str() == MEMORY => None,
            Syntax::Constant(Value::Entity(at)) => Some(at.as_str().trim_end_matches(':').into()),
            _ => return None,
        };
        let many = match layered.items.first()? {
            Syntax::Application(how, _) => match how.to_string().as_str() {
                ":one" => false,
                ":many" => true,
                _ => return None,
            },
            _ => return None,
        };
        let the = format!("{domain}/{name}");
        Some(Asked { the, layer, many })
    }

    /// What a row of `shaped` cannot do without of its subject.
    pub(crate) fn by(shaped: &Shaped) -> Vec<Asked> {
        let mut asked: Vec<Asked> = Vec::new();
        let root = shaped.parts.first();
        for premise in root.iter().flat_map(|root| &root.premises) {
            if let Some(read) = Asked::read(premise, &shaped.entity)
                && !asked.contains(&read)
            {
                asked.push(read);
            }
        }
        asked.sort_by(|one, other| one.the.cmp(&other.the));
        asked
    }
}

/// What `stack` says of `entity` by each relation of `asked`; `None` where no
/// document can write it.
pub(crate) async fn facts<E: Reader>(
    stack: &Stack,
    entity: &Entity,
    asked: &[Asked],
    env: &E,
) -> Result<Option<Facts>, Failed> {
    let constant = Syntax::Constant(Value::Entity(entity.clone()));
    let of = constant.to_string();
    // It is put in a text that is read, and not every entity can be.
    if parse(&of).ok().as_deref() != Some(&[constant]) {
        return Ok(None);
    }
    let failed = |error: &dyn std::fmt::Display| Failed::Branch(error.to_string());
    let concepts = names::concepts(stack, env).await;
    let concepts = concepts.map_err(|error| failed(&error))?;
    let claims = || concepts.values().flatten().map(|concept| &concept.claim);
    let mut lines: Vec<String> = Vec::new();
    let mut lacks = Vec::new();
    for asked in asked {
        let Some(claim) = claims().find(|claim| claim.the == asked.the) else {
            continue;
        };
        let mut said = said(stack, &of, asked, claim, env).await?;
        if said.is_empty() {
            let stored = stored(stack, entity, asked, env).await?;
            said.extend(stored.map(Syntax::Constant));
        }
        if said.is_empty() {
            let why = format!("nothing says `:{}` of it", claim.name);
            lacks.push(Lack {
                line: lines.len(),
                why,
            });
            lines.extend(laid(&of, asked, claim, &Syntax::Blank));
        }
        for value in &said {
            if let Some(why) = misfit(stack, &of, claim, value, env).await? {
                let line = lines.len();
                lacks.push(Lack { line, why });
            }
            lines.extend(laid(&of, asked, claim, value));
        }
    }
    let text = lines.join("\n");
    Ok((!text.is_empty()).then_some(Facts { text, lacks }))
}

/// A concept of the type of `claim`, under [`ASKED`] and of the relation
/// `the`.
fn declared(claim: &Claim, the: &str) -> String {
    format!("(concept {ASKED} :the {the} :as {})", claim.value.form())
}

/// The values a rule or a fact gives `of` by `asked`.
async fn said<E: Reader>(
    stack: &Stack,
    of: &str,
    asked: &Asked,
    claim: &Claim,
    env: &E,
) -> Result<Vec<Syntax>, Failed> {
    let star = if asked.many { "*" } else { "" };
    let layer = asked.layer.as_ref().map(|layer| format!(" :in :{layer}"));
    let layer = layer.unwrap_or_default();
    let text = format!(
        "{}\n(select ({of} {ASKED}{star} ?value{layer}))",
        declared(claim, &claim.the)
    );
    let asked = match Document::check(stack, &text, env).await {
        Ok(asked) => asked,
        Err(Failed::Refused(_)) => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let answered = asked.ask(stack, env).await;
    if let Some(error) = answered.iter().find_map(|answer| answer.error.clone()) {
        return Err(Failed::Branch(error));
    }
    let rows = answered.into_iter().flat_map(|answer| answer.results);
    let value = |row: String| match parse(&row).ok()?.pop()? {
        Syntax::Application(_, said) => said.items.into_iter().nth(1),
        _ => None,
    };
    Ok(rows.filter_map(|row| value(row.text)).collect())
}

/// A value stored of `entity` by `asked`, of whatever type.
async fn stored<E: Reader>(
    stack: &Stack,
    entity: &Entity,
    asked: &Asked,
    env: &E,
) -> Result<Option<Value>, Failed> {
    let layer = asked.layer.as_ref().map(|layer| format!("{layer}:"));
    let layer = layer.as_deref().unwrap_or(MEMORY).parse::<Entity>();
    let (Ok(the), Ok(layer)) = (asked.the.parse::<Relation>(), layer) else {
        return Ok(None);
    };
    let held = AttributeQueryAll::new(
        Term::from(the),
        Term::from(entity.clone()),
        Term::var("is"),
        Term::var("cause"),
    )
    .with_layer(Term::from(layer));
    let held = stack.read(held, &[], env).await;
    let held = held.map_err(|error| Failed::Branch(error.to_string()))?;
    Ok(held.rows.into_iter().next().map(|row| row.is))
}

/// Why `value` is not of the type of `claim`, as the check of a document that
/// writes it says. It is checked under a relation of no concept's, so that
/// nothing else that could refuse it counts: who may write it, or that a rule
/// concludes it.
async fn misfit<E: Reader>(
    stack: &Stack,
    of: &str,
    claim: &Claim,
    value: &Syntax,
    env: &E,
) -> Result<Option<String>, Failed> {
    let fact = format!("({of} {ASKED} {value})");
    let text = format!(
        "{}\n(assert {fact})",
        declared(claim, "xyz.tonk.page/asked")
    );
    let said = match Document::check(stack, &text, env).await {
        Err(Failed::Refused(said)) => said.into_iter().next(),
        Err(error) => return Err(error),
        Ok(_) => None,
    };
    Ok(said.map(|said| {
        let why = said.message.strip_prefix(&fact).unwrap_or(&said.message);
        let name = format!(":{}", claim.name);
        why.trim_start().replace(ASKED, &name)
    }))
}

/// The fact that `value` is `claim`'s of `of`, a record a member a line.
fn laid(of: &str, asked: &Asked, claim: &Claim, value: &Syntax) -> Vec<String> {
    let star = if asked.many { "*" } else { "" };
    let head = format!("({of} :{}{star}", claim.name);
    let members: Vec<(String, String)> = match value {
        Syntax::Map(members) => {
            let members = members.iter();
            // A member's name is read without the colon it is written with.
            let member = |(name, value): &(Syntax, Syntax)| (format!(":{name}"), value.to_string());
            members.map(member).collect()
        }
        Syntax::Constant(Value::Composite(held)) if !held.is_set() => {
            let written = |value: Value| Syntax::Constant(value).to_string();
            let members = held.entries().map(|(name, value)| {
                let name = match name {
                    Value::String(name) => format!(":{name}"),
                    name => written(name),
                };
                (name, written(value))
            });
            members.collect()
        }
        _ => Vec::new(),
    };
    if members.is_empty() {
        return vec![format!("{head} {value})")];
    }
    let last = members.len() - 1;
    let members = members.iter().enumerate().map(|(at, (name, value))| {
        let open = if at == 0 { "  {" } else { "   " };
        let close = if at == last { "})" } else { "" };
        format!("{open}{name} {value}{close}")
    });
    std::iter::once(head).chain(members).collect()
}
