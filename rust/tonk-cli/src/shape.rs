//! A concept as the verbs that take one see it (`tonk assert`, `query`,
//! `retract`, `show`), and the notation each writes.
//!
//! Notation has a claim for each fact and a record that a rule concludes of
//! them. `tonk concept add todo` writes both, by the names a space of an
//! earlier release is converted to:
//!
//! ```clj
//! (concept :todo/title :the xyz.tonk.todo/title :as text)
//! (concept :todo/tag :the xyz.tonk.todo/tag :as text)
//! (concept :tonk/todo :the xyz.tonk/todo :as {:title text})
//! (rule (deduce (?this :tonk/todo {:title ?title}))
//!   (?this :todo/title ?title))
//! ```
//!
//! So a field is the claim that the rule reads for it. It may have a name
//! that has nothing to do with the record's: an earlier release let a person
//! choose. A claim that the rule asks for without a member, and one beside
//! the others that no record reads, `tag`, has many values: a record has one
//! value for a member. A member that a rule makes of something else can be
//! asked, and what it is made of is what an author writes.

use std::collections::{BTreeMap, BTreeSet};

use dialog_corpus::Entity;
use dialog_notation::phase::{Claim, Type};
use dialog_notation::{Syntax, parse_document};
use dialog_query::Value;

mod concluded;

pub use concluded::{Concluded, Reading};

/// The domain of a concept whose name says none.
const DOMAIN: &str = "xyz.tonk";

/// Why a verb writes no notation.
#[derive(Debug, thiserror::Error, PartialEq)]
pub enum ShapeError {
    /// Two concepts end in the name.
    #[error("'{name}' is {}; say which", .fits.join(" and "))]
    Ambiguous {
        /// The name as given.
        name: String,
        /// The names it may stand for.
        fits: Vec<String>,
    },
    /// No field of the concept has the name.
    #[error("unknown field '{field}' on {concept}; valid fields: {}", .valid.join(", "))]
    UnknownField {
        /// The concept.
        concept: String,
        /// The field as given.
        field: String,
        /// The fields it has.
        valid: Vec<String>,
    },
    /// A value is not of its field's type.
    #[error("value '{raw}' is not a valid {kind} for field '{field}'")]
    BadValue {
        /// The field.
        field: String,
        /// Its type.
        kind: String,
        /// The value as given.
        raw: String,
    },
    /// The field's type has no spelling as one argument.
    #[error("field '{field}' holds {kind}, which no flag can say; write it with `tonk eval`")]
    Unsaid {
        /// The field.
        field: String,
        /// Its type.
        kind: String,
    },
    /// A rule concludes the concept of facts that are not its own.
    #[error(
        "{concept} is concluded by a rule, and '{field}' is no fact of its own; \
         write what the rule reads with `tonk eval`"
    )]
    Concluded {
        /// The concept.
        concept: String,
        /// The member with no claim.
        field: String,
    },
    /// No rule concludes the concept, and none acts on it as a command.
    #[error(
        "no rule of this space concludes {concept}, or acts on it as a command; \
         one that Tonk itself acts on is sent with `tonk eval`, as (:{concept}! {{…}})"
    )]
    Unmade {
        /// The concept.
        concept: String,
    },
    /// Every field is given, and a new one would still be none.
    #[error(
        "a rule asks more of {concept} than its fields: a new one is written with `tonk eval`, \
         and what the rule reads with it"
    )]
    Conditional {
        /// The concept.
        concept: String,
    },
    /// The text is no entity.
    #[error("'{raw}' is no entity; one is written like task:one or did:key:z6Mk")]
    BadEntity {
        /// The text as given.
        raw: String,
    },
    /// The name cannot be a relation's.
    #[error("'{raw}' is no usable name: {reason}")]
    BadName {
        /// The name as given.
        raw: String,
        /// What is wrong with it.
        reason: &'static str,
    },
    /// Two fields have one name.
    #[error("the field '{field}' is given twice")]
    Twice {
        /// The field.
        field: String,
    },
    /// The markup is no single tree of the notation.
    #[error("the markup {reason}; it is one form, like [:li ?title]")]
    BadMarkup {
        /// What is wrong with it.
        reason: String,
    },
    /// Every field has many values, so there is no record to conclude.
    #[error("a concept needs at least one field of one value")]
    NoRecord,
}

/// A field of a concept.
#[derive(Clone, Debug, PartialEq)]
pub struct Field {
    /// Its name: `title`.
    pub name: String,
    /// The claim its facts are written by, `todo/title`. None where a rule
    /// concludes it of something else.
    pub claim: Option<String>,
    /// The relation its facts are stored under, `xyz.tonk.todo/title`.
    pub stored: Option<String>,
    /// The type of a value.
    pub kind: Type,
    /// Whether the record holds without it.
    pub optional: bool,
    /// Whether an entity may have many.
    pub many: bool,
    /// Whether its value is one elected of many, so that one written stands
    /// beside the others.
    pub elected: bool,
}

/// A concept: a record, or a claim alone, `todo/title`.
#[derive(Clone, Debug, PartialEq)]
pub struct Shape {
    /// Its short name: `tonk/todo`.
    pub name: String,
    /// The relation it is stored under: `xyz.tonk/todo`.
    pub full: String,
    /// Its fields, those of the record first. Empty for a claim alone.
    pub fields: Vec<Field>,
    /// Its type, where it is a claim alone.
    pub alone: Option<Type>,
    /// Whether every rule that concludes it asks for more than its fields.
    pub conditional: bool,
    /// Whether a rule concludes it.
    pub made: bool,
    /// Whether it is a command: no rule concludes it, and one acts on it.
    pub command: bool,
}

/// `kind` as notation writes it.
fn spelled(kind: &Type) -> String {
    kind.form().to_string()
}

/// `text` as a text of the notation.
pub fn quote(text: &str) -> String {
    Syntax::Constant(Value::String(text.into())).to_string()
}

/// `raw` as an entity of the notation.
pub fn entity(raw: &str) -> Result<String, ShapeError> {
    let bad = || ShapeError::BadEntity { raw: raw.into() };
    let entity: Entity = raw.parse().map_err(|_| bad())?;
    Ok(Syntax::Constant(Value::Entity(entity)).to_string())
}

/// What a question binds a value of `kind` by, called `name`: a variable, and
/// for each entry of a keyed collection one for the key as well.
fn bound(kind: &Type, name: &str) -> String {
    match kind {
        Type::Keyed { .. } => format!("{{?{name}-key ?{name}}}"),
        _ => format!("?{name}"),
    }
}

/// The parts of `fact` as the head of a question with conditions: a list of
/// them in their order.
fn answer(fact: &str) -> String {
    let parts = fact
        .strip_prefix('(')
        .and_then(|fact| fact.strip_suffix(')'));
    format!("[{}]", parts.unwrap_or(fact))
}

/// The last part of `name`, which a person may say alone.
fn last(name: &str) -> &str {
    name.rsplit('/').next().unwrap_or(name)
}

/// The concept `name` stands for among `claims`: the one of that short name,
/// or the only record whose name ends in it. `todo` finds `tonk/todo`.
///
/// `rules` are what the rules of the space read.
pub fn find(
    claims: &[Claim],
    rules: &[Concluded],
    name: &str,
) -> Result<Option<Shape>, ShapeError> {
    let name = name.trim_start_matches(':');
    let exact = claims.iter().find(|claim| claim.name == name);
    if let Some(claim) = exact {
        return Ok(Some(Shape::of(claims, rules, claim)));
    }
    let records = claims
        .iter()
        .filter(|claim| matches!(claim.value, Type::Record(_)) && last(&claim.name) == name);
    let fits: BTreeMap<&str, &Claim> = records.map(|claim| (&*claim.name, claim)).collect();
    match fits.len() {
        0 | 1 => Ok(fits
            .values()
            .next()
            .map(|claim| Shape::of(claims, rules, claim))),
        _ => Err(ShapeError::Ambiguous {
            name: name.into(),
            fits: fits.into_keys().map(Into::into).collect(),
        }),
    }
}

impl Shape {
    /// What `claim` is, with what `rules` and the other claims say of its
    /// fields.
    pub fn of(claims: &[Claim], rules: &[Concluded], claim: &Claim) -> Shape {
        let mut shape = Shape {
            name: claim.name.clone(),
            full: claim.the.clone(),
            fields: Vec::new(),
            alone: None,
            conditional: false,
            made: false,
            command: false,
        };
        let Type::Record(members) = &claim.value else {
            shape.alone = Some(claim.value.clone());
            return shape;
        };
        let by: Vec<&Concluded> = rules.iter().filter(|rule| rule.the == claim.the).collect();
        shape.made = !by.is_empty();
        shape.conditional = shape.made && by.iter().all(|rule| rule.conditions);
        let own = |name: &str| format!("{}/{name}", claim.the.replacen('/', ".", 1));
        // A record beside it is another concept, and no field.
        let plain = |claim: &&Claim| !matches!(claim.value, Type::Record(_));
        let at = |the: &str| claims.iter().filter(plain).find(|one| one.the == the);

        for (name, member) in members {
            let own = own(name);
            let read: Vec<&Reading> = by
                .iter()
                .filter_map(|rule| rule.members.get(name))
                .collect();
            let reading = match &read[..] {
                // No rule is read yet, or a record is stored as it is.
                [] if by.is_empty() => Some((own, false)),
                [] => None,
                [first, rest @ ..] if rest.iter().all(|one| one == first) => {
                    Some((first.the.clone(), first.elected))
                }
                // Rules that read different facts agree on none, but for the
                // one that is named as the field is.
                several => several
                    .iter()
                    .find(|one| one.the == own)
                    .map(|one| (one.the.clone(), one.elected)),
            };
            let held = reading.and_then(|(the, elected)| Some((at(&the)?, elected)));
            shape.fields.push(Field {
                name: name.clone(),
                claim: held.map(|(claim, _)| claim.name.clone()),
                stored: held.map(|(claim, _)| claim.the.clone()),
                kind: member.kind.clone(),
                optional: member.optional,
                many: false,
                elected: held.is_some_and(|(_, elected)| elected),
            });
        }

        // What every rule a new one may hold by asks for, and no member shows.
        let mut free = by.clone();
        if !shape.conditional {
            free.retain(|rule| !rule.conditions);
        }
        let mut needed = free
            .first()
            .map_or_else(Default::default, |rule| rule.needs.clone());
        needed.retain(|the| free.iter().all(|rule| rule.needs.contains(the)));
        shape.conditional |= needed.iter().any(|the| at(the).is_none());
        let beside = shape.beside(claims, rules, claim);
        for claim in claims.iter().filter(plain) {
            let name = last(&claim.the.replace('.', "/")).to_string();
            let required = needed.contains(&claim.the);
            let taken = shape.fields.iter().any(|field| field.name == name);
            if taken || !(required || beside(&claim.the)) {
                // One that is needed and has no name of its own is asked for
                // by no flag.
                shape.conditional |= taken && required;
                continue;
            }
            shape.fields.push(Field {
                name,
                claim: Some(claim.name.clone()),
                stored: Some(claim.the.clone()),
                kind: claim.value.clone(),
                optional: !required,
                many: true,
                elected: false,
            });
        }
        shape
    }

    /// Whether a relation is a field of many values that no rule tells of: it
    /// is in the record's own domain, or in the one that holds all the
    /// record's facts and those of no other record.
    fn beside<'a>(
        &self,
        claims: &'a [Claim],
        rules: &'a [Concluded],
        claim: &'a Claim,
    ) -> impl Fn(&str) -> bool + use<'a> {
        let domain = |the: &str| the.rsplit_once('/').map(|(domain, _)| domain.to_string());
        let own = claim.the.replacen('/', ".", 1);
        let held: BTreeSet<_> = self
            .fields
            .iter()
            .filter_map(|field| domain(field.stored.as_deref()?))
            .collect();
        let shared = match &held.into_iter().collect::<Vec<_>>()[..] {
            [one] => Some(one.clone()),
            _ => None,
        };
        // One with a record in it, `xyz.tonk`, is the domain of many things.
        let shared = shared.filter(|shared| {
            let reads = |rule: &Concluded| {
                let members = rule.members.values().map(|reading| &reading.the);
                members
                    .chain(&rule.needs)
                    .any(|the| domain(the).as_ref() == Some(shared))
            };
            let other = rules
                .iter()
                .any(|rule| rule.the != claim.the && reads(rule));
            let records = claims
                .iter()
                .filter(|one| matches!(one.value, Type::Record(_)) && one.the != claim.the);
            !other
                && !records
                    .into_iter()
                    .any(|one| domain(&one.the).as_ref() == Some(shared))
        });
        move |the| {
            let held = domain(the);
            held.as_ref() == Some(&own) || (held.is_some() && held == shared)
        }
    }

    /// The field `name`.
    pub fn field(&self, name: &str) -> Result<&Field, ShapeError> {
        let field = self.fields.iter().find(|field| field.name == name);
        field.ok_or_else(|| ShapeError::UnknownField {
            concept: self.name.clone(),
            field: name.into(),
            valid: self.fields.iter().map(|field| field.name.clone()).collect(),
        })
    }

    /// The fields and what is said of each.
    fn said<'a>(
        &'a self,
        pairs: &'a [(String, String)],
    ) -> Result<Vec<(&'a Field, String)>, ShapeError> {
        let mut said: Vec<(&Field, String)> = Vec::new();
        for (name, raw) in pairs {
            let field = self.field(name)?;
            if !field.many && said.iter().any(|(other, _)| other.name == *name) {
                return Err(ShapeError::Twice {
                    field: name.clone(),
                });
            }
            said.push((field, field.value(raw)?));
        }
        Ok(said)
    }

    /// Every fact `pairs` says of `subject`, written.
    ///
    /// A field of one value takes the place of the one before it, and one of
    /// many stands beside the others. Fields that are left out are left as
    /// they are.
    pub fn assert(&self, subject: &str, pairs: &[(String, String)]) -> Result<String, ShapeError> {
        let mut text = format!("(assert ({}", entity(subject)?);
        for (field, value) in self.said(pairs)? {
            text += &format!(" {} {value}", field.relation(self)?);
        }
        Ok(text + "))\n")
    }

    /// The command with `pairs`, sent.
    pub fn send(&self, pairs: &[(String, String)]) -> Result<String, ShapeError> {
        let said = self.said(pairs)?;
        let members = said
            .iter()
            .map(|(field, value)| format!(":{} {value}", field.name));
        let members: Vec<String> = members.collect();
        Ok(format!("(:{}! {{{}}})\n", self.name, members.join(" ")))
    }

    /// The entity a new one is given: the same for the same values, so that
    /// a write sent twice makes one.
    ///
    /// One that would be none is refused: where a rule asks for what no field
    /// says.
    pub fn mint(&self, pairs: &[(String, String)]) -> Result<String, ShapeError> {
        if self.conditional {
            return Err(ShapeError::Conditional {
                concept: self.name.clone(),
            });
        }
        let mut said = self.said(pairs)?;
        said.sort_by(|(one, a), (other, b)| (&one.name, a).cmp(&(&other.name, b)));
        let mut hash = blake3::Hasher::new();
        for part in [&*self.full].into_iter().chain(
            said.iter()
                .flat_map(|(field, value)| [&*field.name, &**value]),
        ) {
            hash.update(&(part.len() as u64).to_le_bytes());
            hash.update(part.as_bytes());
        }
        let hash = hash.finalize().to_hex();
        Ok(format!("{}:{}", last(&self.name), &hash[..32]))
    }

    /// Every one of it, or `subject` alone, where each of `filters` holds.
    ///
    /// The first question answers with the record. Each field of many values
    /// has one of its own after it, a row for each value.
    pub fn query(
        &self,
        subject: Option<&str>,
        filters: &[(String, String)],
    ) -> Result<String, ShapeError> {
        let subject = subject.map_or(Ok("?this".into()), entity)?;
        if let Some(kind) = &self.alone {
            if let Some((name, _)) = filters.first() {
                self.field(name)?;
            }
            let value = bound(kind, "value");
            let each = match kind {
                Type::Keyed { .. } => "*",
                _ => "",
            };
            let name = &self.name;
            return Ok(format!("(select ({subject} :{name}{each} {value}))\n"));
        }
        let said = self.said(filters)?;
        let mut members = Vec::new();
        for field in self.fields.iter().filter(|field| !field.many) {
            let name = &field.name;
            let filter = said.iter().find(|(said, _)| said.name == *name);
            members.push(match (filter, field.optional) {
                (Some((_, value)), _) => format!(":{name} {value}"),
                (None, true) => format!(":{name} (option ?{name})"),
                (None, false) => format!(":{name} ?{name}"),
            });
        }
        let record = format!("({subject} :{} {{{}}})", self.name, members.join(" "));
        let mut narrowed = String::new();
        for (field, value) in said.iter().filter(|(field, _)| field.many) {
            narrowed += &format!("\n  ({subject} {} {value})", field.relation(self)?);
        }
        // A question with conditions says what an answer is: here the parts of
        // the fact it finds, which [`crate::rows`] reads as that fact.
        let mut text = match narrowed.is_empty() {
            true => format!("(select {record})\n"),
            false => format!("(select {}\n  {record}{narrowed})\n", answer(&record)),
        };
        for field in self.fields.iter().filter(|field| field.many) {
            let relation = field.relation(self)?;
            // The record's variables are in the same question.
            let value = bound(&field.kind, &format!("each-{}", field.name));
            let fact = format!("({subject} {relation} {value})");
            text += &format!(
                "(select {}\n  {fact}\n  {record}{narrowed})\n",
                answer(&fact)
            );
        }
        Ok(text)
    }

    /// The relations its facts are stored under, one of them ending in `/`
    /// where it has a relation for each key.
    pub fn stored(&self) -> BTreeSet<String> {
        let relation = |full: String, kind: &Type| match kind {
            Type::Keyed { .. } => format!("{}/", full.replacen('/', ".", 1)),
            _ => full,
        };
        match &self.alone {
            Some(kind) => [relation(self.full.clone(), kind)].into(),
            None => {
                let fields = self.fields.iter();
                fields
                    .filter_map(|field| Some(relation(field.stored.clone()?, &field.kind)))
                    .collect()
            }
        }
    }

    /// The relation of the `facet` of its view: `xyz.tonk.todo.view/ui`.
    pub fn drawn(&self, facet: &str) -> String {
        let (domain, own) = self.full.split_once('/').unwrap_or(("", &self.full));
        format!("{domain}.{own}.view/{facet}")
    }

    /// The document that makes `markup` the `facet` of its view: `ui` draws
    /// one, and `directory` draws them all.
    ///
    /// Each `?name` of the markup is the field of that name, and `?this` the
    /// entity itself.
    pub fn view(&self, facet: &str, markup: &str) -> Result<String, ShapeError> {
        let bad = |reason: String| ShapeError::BadMarkup { reason };
        part(facet, facet)?;
        let parsed = parse_document(markup);
        if let Some(wrong) = parsed.diagnostics.first() {
            return Err(bad(format!("does not read: {}", wrong.message)));
        }
        let [tree] = &parsed.trees[..] else {
            return Err(bad(format!("holds {} forms", parsed.trees.len())));
        };
        let mut named = Vec::new();
        tree.variables(&mut named);
        let mut members = Vec::new();
        let mut reads = String::new();
        let mut seen = BTreeSet::new();
        for name in named.iter().filter(|name| *name != "this") {
            if !seen.insert(name) {
                continue;
            }
            let field = self.field(name)?;
            if field.many {
                reads += &format!("\n  (?this {} ?{name})", field.relation(self)?);
            } else if field.optional {
                members.push(format!(":{name} (option ?{name})"));
            } else {
                members.push(format!(":{name} ?{name}"));
            }
        }
        let record = match members.is_empty() {
            true => "_".into(),
            false => format!("{{{}}}", members.join(" ")),
        };
        let own = last(&self.full);
        let subject = match facet {
            // It is of the concept and of no one entity.
            "directory" => format!("tonk:{}", self.name),
            _ => "?this".into(),
        };
        // A name no field has, since a field may be called `view`.
        let mut drawn = "markup".to_string();
        while named.contains(&drawn) {
            drawn += "-";
            drawn += "of-view";
        }
        Ok(format!(
            "(concept :{own}-view/{facet} :the {} :as {{:html any}})\n\
             (view/html ({subject} :{own}-view/{facet} ?{drawn})\n  (?this :{} {record}){reads}\n  \
             (?{drawn} = {}))\n",
            self.drawn(facet),
            self.name,
            markup.trim(),
        ))
    }

    /// The fact of `field`, or every fact of it, taken back.
    pub fn retract(&self, subject: &str, field: Option<&str>) -> Result<String, ShapeError> {
        let subject = entity(subject)?;
        let taken: Vec<&Field> = match field {
            Some(name) => vec![self.field(name)?],
            None => {
                let held = self.fields.iter().filter(|field| field.claim.is_some());
                let held: Vec<&Field> = held.collect();
                // While a field it cannot be without stands, so does it.
                match self.fields.iter().find(|field| !field.optional) {
                    Some(first) if held.iter().all(|field| field.optional) => vec![first],
                    _ => held,
                }
            }
        };
        let mut text = String::new();
        for field in taken {
            // With the star, a value that two devices wrote apart goes too,
            // and does not come back when the one read is taken.
            let relation = field.relation(self)?;
            let relation = relation.trim_end_matches('*');
            text += &format!("(retract ({subject} {relation}* _))\n");
        }
        Ok(text)
    }
}

impl Field {
    /// The type of a value, as notation writes it.
    pub fn spelled(&self) -> String {
        spelled(&self.kind)
    }

    /// What its facts are written by: `:todo/title`, and `:todo/tag*` where
    /// there may be many.
    fn relation(&self, of: &Shape) -> Result<String, ShapeError> {
        let Some(claim) = &self.claim else {
            if !of.made {
                return Err(ShapeError::Unmade {
                    concept: of.name.clone(),
                });
            }
            return Err(ShapeError::Concluded {
                concept: of.name.clone(),
                field: self.name.clone(),
            });
        };
        let star = if self.many || self.elected { "*" } else { "" };
        Ok(format!(":{claim}{star}"))
    }

    /// `raw`, a flag's text, as a value of its type.
    fn value(&self, raw: &str) -> Result<String, ShapeError> {
        let bad = || ShapeError::BadValue {
            field: self.name.clone(),
            kind: spelled(&self.kind),
            raw: raw.into(),
        };
        let unsaid = || ShapeError::Unsaid {
            field: self.name.clone(),
            kind: spelled(&self.kind),
        };
        let value = match &self.kind {
            Type::Any => Value::String(raw.into()),
            Type::Enum(cases) => {
                let case = raw.trim_start_matches(':');
                let known = cases.iter().any(|known| known == case);
                return known.then(|| format!(":{case}")).ok_or_else(bad);
            }
            Type::Word(word) => match word.split(':').next().unwrap_or(word) {
                "text" => Value::String(raw.into()),
                "boolean" => Value::Boolean(raw.parse().map_err(|_| bad())?),
                "natural" => Value::UnsignedInt(raw.parse().map_err(|_| bad())?),
                "integer" => Value::SignedInt(raw.parse().map_err(|_| bad())?),
                "float" => {
                    let number: f64 = raw.parse().map_err(|_| bad())?;
                    match number.is_finite() {
                        true => Value::Float(number),
                        false => return Err(bad()),
                    }
                }
                "entity" => Value::Entity(raw.parse().map_err(|_| bad())?),
                _ => return Err(unsaid()),
            },
            Type::Keyword | Type::Record(_) | Type::Keyed { .. } => return Err(unsaid()),
        };
        Ok(Syntax::Constant(value).to_string())
    }
}

/// A field of a concept that is not declared yet.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewField {
    /// Its name.
    pub name: String,
    /// The word of its type.
    pub kind: String,
    /// Whether an entity may have many.
    pub many: bool,
}

/// Whether `part` can be a part of a relation's name.
fn part(raw: &str, part: &str) -> Result<(), ShapeError> {
    let bad = |reason| {
        Err(ShapeError::BadName {
            raw: raw.into(),
            reason,
        })
    };
    let plain = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-';
    match part.chars().next() {
        None => bad("a part of it is empty"),
        Some(first) if !first.is_ascii_lowercase() => bad("it must start with a lowercase letter"),
        _ if !part.chars().all(plain) => bad("it may hold lowercase letters, digits and '-'"),
        _ if part.ends_with('-') => bad("it may not end with '-'"),
        _ => Ok(()),
    }
}

/// The document that declares the concept `name`: a claim for each field, and
/// the record that a rule concludes of those with one value.
pub fn declare(
    name: &str,
    description: Option<&str>,
    fields: &[NewField],
) -> Result<String, ShapeError> {
    let (space, own) = name.split_once('/').unwrap_or(("", name));
    part(name, own)?;
    let (domain, short) = match space {
        "" => (DOMAIN.to_string(), "tonk"),
        space => {
            part(name, space)?;
            (format!("{DOMAIN}.{space}"), space)
        }
    };
    let mut text = String::new();
    for (at, field) in fields.iter().enumerate() {
        part(&field.name, &field.name)?;
        if fields[..at].iter().any(|other| other.name == field.name) {
            return Err(ShapeError::Twice {
                field: field.name.clone(),
            });
        }
        text += &format!(
            "(concept :{own}/{field} :the {domain}.{own}/{field} :as {kind})\n",
            field = field.name,
            kind = field.kind,
        );
    }
    let single = || fields.iter().filter(|field| !field.many);
    if single().next().is_none() {
        return Err(ShapeError::NoRecord);
    }
    let each = |spell: &dyn Fn(&NewField) -> String| single().map(spell).collect::<Vec<_>>();
    let kinds = each(&|field| format!(":{} {}", field.name, field.kind)).join(" ");
    let binds = each(&|field| format!(":{0} ?{0}", field.name)).join(" ");
    let reads = each(&|field| format!("\n  (?this :{own}/{0} ?{0})", field.name)).concat();
    let description = match description {
        Some(text) => text.to_string(),
        None => format!("A {own}."),
    };
    text += &format!(
        "(concept :{short}/{own} :the {domain}/{own} :as {{{kinds}}} @description {})\n\
         (rule (deduce (?this :{short}/{own} {{{binds}}})){reads})\n",
        quote(&description),
    );
    Ok(text)
}

/// The texts of a custom element, each by its name.
#[derive(Clone, Copy, Debug, Default)]
pub struct Texts<'a> {
    /// Its methods, as JavaScript.
    pub methods: &'a [(String, String)],
    /// Its attributes, with their defaults.
    pub attributes: &'a [(String, String)],
    /// Its getters, as JavaScript.
    pub getters: &'a [(String, String)],
    /// Its setters, as JavaScript.
    pub setters: &'a [(String, String)],
}

/// The document that defines the custom element `tag`, or changes the texts
/// given of one: each is a fact of its own, and the others stay.
pub fn element(tag: &str, description: Option<&str>, texts: Texts<'_>) -> String {
    let mut text = format!("(assert (id:{tag} :name/referent tonk:element/{tag}))\n");
    let element = format!("tonk:element/{tag}");
    if let Some(description) = description {
        let description = quote(description);
        text += &format!("(assert ({element} :element/description {description}))\n");
    }
    for (relation, entries) in [
        ("attribute", texts.attributes),
        ("getter", texts.getters),
        ("setter", texts.setters),
        ("method", texts.methods),
    ] {
        for (name, value) in entries {
            text += &format!(
                "(assert ({element} :element/{relation} {{{} {}}}))\n",
                quote(name),
                quote(value)
            );
        }
    }
    text
}

#[cfg(test)]
mod tests;
