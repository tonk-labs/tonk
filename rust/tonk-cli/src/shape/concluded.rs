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

use dialog_query::rule::DeductiveRule;
use serde_json::Value;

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
    /// What `rule` reads, where it concludes a record.
    pub fn of(rule: &DeductiveRule) -> Option<Concluded> {
        // As it is stored, which is a form that every release after it reads.
        Concluded::read(&serde_json::to_value(rule).ok()?)
    }

    fn read(rule: &Value) -> Option<Concluded> {
        let [head] = &rule["deduce"].as_array()?[..] else {
            return None;
        };
        let subject = variable(&head["of"])?;
        let mut held: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
        for entry in head["is"]["match"]["map"].as_array()? {
            if let (Some(name), Some(value)) = (entry[0]["text:"].as_str(), variable(&entry[1])) {
                held.entry(value).or_default().insert(name);
            }
        }
        let known = ["deduce", "when", "description"];
        let mut found = Concluded {
            the: head["attribute"]["the"].as_str()?.to_string(),
            members: BTreeMap::new(),
            needs: BTreeSet::new(),
            conditions: !rule.as_object()?.keys().all(|key| known.contains(&&**key)),
        };
        let mut read: BTreeSet<&str> = BTreeSet::new();
        let mut twice: BTreeSet<&str> = BTreeSet::new();
        for premise in rule["when"].as_array().into_iter().flatten() {
            let Some((reading, value)) = fact(premise, subject) else {
                found.conditions = true;
                // What it says of a member may not be what a fact holds.
                continue;
            };
            let blank = value.get("?").is_some_and(|value| value["name"].is_null());
            match variable(value) {
                Some(value) if held.contains_key(value) => {
                    if !read.insert(value) {
                        twice.insert(value);
                    }
                    for name in &held[value] {
                        found.members.insert(name.to_string(), reading.clone());
                    }
                }
                None if blank => {
                    found.needs.insert(reading.the);
                }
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

/// The name of the variable `term` is.
fn variable(term: &Value) -> Option<&str> {
    term["?"]["name"].as_str()
}

/// The relation of `subject` that `premise` reads and the value it asks for,
/// where a fact that is written to the space answers it.
fn fact<'a>(premise: &'a Value, subject: &str) -> Option<(Reading, &'a Value)> {
    let (asked, said) = (premise["assert"].as_object()?, &premise["where"]);
    let kept = matches!(&said["in"], Value::Null) || said["in"] == "memory:";
    if !kept || variable(&said["of"]) != Some(subject) {
        return None;
    }
    let the = asked.get("the")?;
    let the = match the["symbol:"].as_str() {
        Some(the) => the,
        // A collection asked for one key is a condition.
        None if said["key"]["?"]["name"].is_null() && said["key"].get("?").is_some() => {
            the["domain"].as_str()?
        }
        None => return None,
    };
    let the = the.to_string();
    let elected = asked.contains_key("pick");
    Some((Reading { the, elected }, &said["is"]))
}
