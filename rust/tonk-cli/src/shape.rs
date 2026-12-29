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
//! So a field is the claim in the record's own domain, `xyz.tonk.todo/…`. One
//! the record does not name, `tag`, has many values: a record has one value
//! for a member. A concept with a member that has no such claim is concluded
//! of something else. It can be asked, and what it is concluded of is what an
//! author writes.

use std::collections::{BTreeMap, BTreeSet};

use dialog_corpus::Entity;
use dialog_notation::phase::{Claim, Type};
use dialog_notation::{Syntax, parse_document};
use dialog_query::Value;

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
    /// The type of a value.
    pub kind: Type,
    /// Whether the record holds without it.
    pub optional: bool,
    /// Whether an entity may have many.
    pub many: bool,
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

/// The last part of `name`, which a person may say alone.
fn last(name: &str) -> &str {
    name.rsplit('/').next().unwrap_or(name)
}

/// The concept `name` stands for among `claims`: the one of that short name,
/// or the only record whose name ends in it. `todo` finds `tonk/todo`.
pub fn find(claims: &[Claim], name: &str) -> Result<Option<Shape>, ShapeError> {
    let name = name.trim_start_matches(':');
    let exact = claims.iter().find(|claim| claim.name == name);
    if let Some(claim) = exact {
        return Ok(Some(Shape::of(claims, claim)));
    }
    let records = claims
        .iter()
        .filter(|claim| matches!(claim.value, Type::Record(_)) && last(&claim.name) == name);
    let fits: BTreeMap<&str, &Claim> = records.map(|claim| (&*claim.name, claim)).collect();
    match fits.len() {
        0 | 1 => Ok(fits.values().next().map(|claim| Shape::of(claims, claim))),
        _ => Err(ShapeError::Ambiguous {
            name: name.into(),
            fits: fits.into_keys().map(Into::into).collect(),
        }),
    }
}

impl Shape {
    /// What `claim` is, with what the others say of its fields.
    pub fn of(claims: &[Claim], claim: &Claim) -> Shape {
        let mut shape = Shape {
            name: claim.name.clone(),
            full: claim.the.clone(),
            fields: Vec::new(),
            alone: None,
        };
        let Type::Record(members) = &claim.value else {
            shape.alone = Some(claim.value.clone());
            return shape;
        };
        let domain = format!("{}/", claim.the.replacen('/', ".", 1));
        let own: BTreeMap<&str, &Claim> = claims
            .iter()
            .filter_map(|other| Some((other.the.strip_prefix(&domain)?, other)))
            .collect();
        for (name, member) in members {
            shape.fields.push(Field {
                name: name.clone(),
                claim: own.get(&**name).map(|claim| claim.name.clone()),
                kind: member.kind.clone(),
                optional: member.optional,
                many: false,
            });
        }
        for (name, claim) in own {
            // A record beside it is another concept, and no field.
            let field = !matches!(claim.value, Type::Record(_));
            if field && !members.iter().any(|(member, _)| member == name) {
                shape.fields.push(Field {
                    name: name.into(),
                    claim: Some(claim.name.clone()),
                    kind: claim.value.clone(),
                    optional: true,
                    many: true,
                });
            }
        }
        shape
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

    /// The entity a new one is given: the same for the same values, so that
    /// a write sent twice makes one.
    pub fn mint(&self, pairs: &[(String, String)]) -> Result<String, ShapeError> {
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
        if self.alone.is_some() {
            if let Some((name, _)) = filters.first() {
                self.field(name)?;
            }
            return Ok(format!("(select ({subject} :{} ?value))\n", self.name));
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
        let mut text = format!("(select {record}{narrowed})\n");
        for field in self.fields.iter().filter(|field| field.many) {
            let relation = field.relation(self)?;
            text += &format!(
                "(select ({subject} {relation} ?{})\n  {record}{narrowed})\n",
                // The record's variables are in the same question.
                format_args!("each-{}", field.name),
            );
        }
        Ok(text)
    }

    /// The relations its facts are stored under, one of them ending in `/`
    /// where it has a relation for each key.
    pub fn stored(&self) -> BTreeSet<String> {
        let domain = self.full.replacen('/', ".", 1);
        let relation = |full: String, kind: &Type| match kind {
            Type::Keyed { .. } => format!("{}/", full.replacen('/', ".", 1)),
            _ => full,
        };
        match &self.alone {
            Some(kind) => [relation(self.full.clone(), kind)].into(),
            None => {
                let fields = self.fields.iter();
                fields
                    .map(|field| relation(format!("{domain}/{}", field.name), &field.kind))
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
            None => self.fields.iter().collect(),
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
            return Err(ShapeError::Concluded {
                concept: of.name.clone(),
                field: self.name.clone(),
            });
        };
        let star = if self.many { "*" } else { "" };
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
