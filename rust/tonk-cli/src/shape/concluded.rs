//! What a stored rule that concludes a record reads for each of its members.
//!
//! ```clj
//! (rule (deduce (?this :checklist/list {:title ?title}))
//!   (?this :tonk-checklist/title ?title)
//!   (?this :tonk-checklist/item _))
//! ```
//!
//! says that `title` is written by `:tonk-checklist/title`, and that a list
//! is none before it has an `item`. The names of the relations need not have
//! anything to do with the record's: a space of an earlier release could
//! declare a field of any.

use std::collections::{BTreeMap, BTreeSet};

use dialog_query::definition::{
    Collection, Deduce, Definition, Fact, Layer, Member, NamedDefinition, Pick, Premise, Shape,
    Term, The, Written,
};
use dialog_query::{Entity, Value};

/// How the value of a member is read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reading {
    /// The relation that holds it: `tonk.checklist/title`.
    pub the: String,
    /// Whether it is one elected of many, the greatest say, so that a value
    /// written stands beside the others.
    pub elected: bool,
}

/// What one rule reads to conclude a record.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Concluded {
    /// The record's relation: `tonk.checklist/list`.
    pub the: String,
    /// The members that are facts of the entity itself, as they are written.
    pub members: BTreeMap<String, Reading>,
    /// The relations that must hold something, whatever it is.
    pub needs: BTreeSet<String>,
    /// Whether it asks for anything else, so that an entity may have every
    /// member and be none.
    pub conditions: bool,
}

impl Concluded {
    /// What the rule stored under `rule` as `body` reads, where it concludes a
    /// record.
    pub fn of(rule: &Entity, body: &Value) -> Option<Concluded> {
        // One this release can't read is set aside, and concludes nothing.
        match NamedDefinition::read(rule, body).ok()?.definition() {
            Definition::Deduce(rule) => Concluded::read(rule),
            Definition::Induce(_) => None,
        }
    }

    fn read(rule: &Deduce) -> Option<Concluded> {
        let [head] = &rule.assert[..] else {
            return None;
        };
        let subject = variable(&head.of)?;
        let (The::Relation(the), Written::Each(is)) = (&head.the, &head.is) else {
            return None;
        };
        let mut held: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
        match is {
            Shape::Record { entries, .. } => {
                for (name, value) in entries {
                    if let (Value::String(name), Some((value, _))) = (name, named(value)) {
                        held.entry(value).or_default().insert(name);
                    }
                }
            }
            // One of no member, or of members that are all constants.
            Shape::Term(Term::Constant(Value::Composite(_))) => {}
            _ => return None,
        }
        let mut found = Concluded {
            the: the.to_string(),
            members: BTreeMap::new(),
            needs: BTreeSet::new(),
            conditions: false,
        };
        let mut read: BTreeSet<&str> = BTreeSet::new();
        let mut twice: BTreeSet<&str> = BTreeSet::new();
        for member in &rule.when {
            let said = match member {
                // What type a variable is of says nothing that the claim of
                // the relation doesn't.
                Member::Holds(Premise::Typed(_)) => continue,
                Member::Holds(premise) => reading(premise, subject),
                Member::Unless(_) => None,
            };
            match said {
                Some((reading, Held::Variable(value))) if held.contains_key(value) => {
                    if !read.insert(value) {
                        twice.insert(value);
                    }
                    for name in &held[value] {
                        found.members.insert(name.to_string(), reading.clone());
                    }
                }
                Some((reading, Held::Anything)) => {
                    found.needs.insert(reading.the);
                }
                // What it says of a member may not be what a fact holds.
                _ => found.conditions = true,
            }
        }
        // Two facts that have to agree are not written by one flag.
        for name in twice.iter().flat_map(|value| &held[value]) {
            found.members.remove(*name);
            found.conditions = true;
        }
        let members: BTreeSet<&String> = found.members.values().map(|one| &one.the).collect();
        let needs = found.needs.iter().filter(|the| !members.contains(the));
        found.needs = needs.cloned().collect();
        Some(found)
    }
}

/// What a premise asks of the value of a fact.
enum Held<'a> {
    /// The rule goes on with it under this name.
    Variable(&'a str),
    /// It is there, whatever it is.
    Anything,
}

/// The name of the variable `term` is.
fn variable(term: &Term) -> Option<&str> {
    match term {
        Term::Variable { name, .. } => Some(name),
        _ => None,
    }
}

/// The name of the variable that `shape` is, and whether it may be missing.
fn named(shape: &Shape) -> Option<(&str, bool)> {
    match shape {
        Shape::Term(term) => Some((variable(term)?, false)),
        Shape::Optional(shape) => Some((named(shape)?.0, true)),
        _ => None,
    }
}

/// The relation of `subject` that `premise` reads and the value it asks for,
/// where a fact that is written to the space answers it.
fn reading<'a>(premise: &'a Premise, subject: &str) -> Option<(Reading, Held<'a>)> {
    match premise {
        Premise::Fact(fact) => {
            let the = relation(fact, subject)?;
            let elected = matches!(fact.pick, Pick::Max | Pick::Min);
            let held = match &fact.is {
                Shape::Term(Term::Blank { .. }) => Held::Anything,
                shape => Held::Variable(named(shape)?.0),
            };
            Some((Reading { the, elected }, held))
        }
        // `(?best = (max ?one))`, the greatest of all that one relation holds.
        Premise::Collected(all) => {
            let (Collection::Max | Collection::Min, [Member::Holds(Premise::Fact(fact))]) =
                (&all.into, &all.when[..])
            else {
                return None;
            };
            let (one, _) = named(&all.of)?;
            if named(&fact.is) != Some((one, false)) {
                return None;
            }
            let the = relation(fact, subject)?;
            let held = Held::Variable(variable(&all.gives)?);
            Some((Reading { the, elected: true }, held))
        }
        _ => None,
    }
}

/// The relation that `fact` reads of `subject`, where it is one that is
/// written to the space.
fn relation(fact: &Fact, subject: &str) -> Option<String> {
    let kept = match &fact.layer {
        Layer::Unsaid => true,
        Layer::Named(layer) => layer.as_str() == "memory:",
        Layer::Variable(_) => false,
    };
    if !kept || variable(&fact.of) != Some(subject) {
        return None;
    }
    match &fact.the {
        The::Relation(the) => Some(the.to_string()),
        The::Entry {
            domain,
            name: Term::Blank { .. },
            ..
        } => Some(domain.to_string()),
        // A collection asked for one key is a condition.
        The::Entry { .. } => None,
    }
}
