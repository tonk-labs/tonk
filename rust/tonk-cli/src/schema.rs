//! The concepts a branch holds: what `tonk concept` lists, `tonk show`
//! describes, and the data verbs write by.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt::Write as _;

use anyhow::{Context, Result, anyhow};
use dialog_corpus::Entity;
use dialog_notation::phase::{Claim, Type};
use dialog_notation::store::Read as _;
use dialog_notation::{StoredClaim, Syntax, parse_document};
use dialog_query::attribute::query::all::AttributeQueryAll;
use dialog_query::rule::DeductiveRule;
use dialog_query::{AttributeQuery, Output as _, Relation, Term, Value, attribute};
use dialog_repository::MEMORY;
use tonk_document::names::{Concept, concepts};

use crate::shape::{self, Concluded, Shape, quote};
use crate::site::TonkSite;

/// Slim summary of one named concept on the branch — just enough
/// for `tonk concept` to print.
#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConceptSummary {
    /// Its short name: `tonk/todo`.
    pub name: String,
    /// The entity of what it declares.
    pub entity: String,
    /// What is said of it, where something is.
    pub description: Option<String>,
    /// The names of its fields.
    pub fields: Vec<String>,
    /// Typed field details for workflow-oriented clients.
    pub field_specs: Vec<FieldSummary>,
}

/// Agent-facing summary of one concept field.
#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FieldSummary {
    /// Flag name accepted by `tonk assert`.
    pub name: String,
    /// The type of a value, as notation writes it.
    pub value_type: String,
    /// `one` or `many`.
    pub cardinality: String,
    /// Whether minting a new instance requires this field.
    pub required: bool,
    /// What is said of the field's own concept, where something is.
    pub description: String,
}

/// One concept of the branch.
#[derive(Clone, Debug)]
pub struct ConceptInfo {
    /// Its fields and how each is written.
    pub shape: Shape,
    /// The entity of what it declares.
    pub entity: String,
    /// What is said of it, where something is.
    pub description: Option<String>,
    /// What is said of its fields, by their names.
    pub said: BTreeMap<String, String>,
}

impl ConceptInfo {
    /// Its fields, typed.
    pub fn field_specs(&self) -> Vec<FieldSummary> {
        let fields = self.shape.fields.iter();
        fields
            .map(|field| FieldSummary {
                name: field.name.clone(),
                value_type: field.spelled(),
                cardinality: if field.many { "many" } else { "one" }.into(),
                required: !field.optional,
                description: self.said.get(&field.name).cloned().unwrap_or_default(),
            })
            .collect()
    }
}

/// Every concept a branch holds.
#[derive(Clone, Debug, Default)]
pub struct Schema {
    concepts: Vec<Concept>,
    /// What the rules read to conclude those that are records.
    rules: Vec<Concluded>,
    /// The relations of the commands that a rule acts on.
    heard: BTreeSet<String>,
}

impl Schema {
    /// What the active branch of `site` holds.
    pub async fn read(site: &TonkSite) -> Result<Schema> {
        let session = site.branch_to_read().await?;
        let stack = session.state.stack();
        let source: Relation = "dialog.rule/source".parse().context("a name of dialog's")?;
        let memory: Entity = MEMORY.parse().context("a layer of dialog's")?;
        let rules = AttributeQueryAll::new(
            Term::from(source),
            Term::var("of"),
            Term::var("is"),
            Term::var("cause"),
        )
        .with_layer(Term::from(memory));
        let on: Relation = "dialog.rule/on".parse().context("a name of dialog's")?;
        let heard = AttributeQueryAll::new(
            Term::from(on),
            Term::var("of"),
            Term::var("is"),
            Term::var("cause"),
        );
        let heard = stack.read(heard, &[], &site.operator).await;
        let heard = heard.map_err(|error| anyhow!("read what the rules act on: {error}"))?;
        let heard = heard.rows.into_iter().filter_map(|row| match row.is {
            Value::Entity(on) => Some(on.as_str().strip_prefix("on:")?.to_string()),
            _ => None,
        });
        let read = concepts(stack, &site.operator).await;
        let read = read.map_err(|error| anyhow!("read the concepts of the branch: {error}"))?;
        let rules = stack.read(rules, &[], &site.operator).await;
        let rules = rules.map_err(|error| anyhow!("read the rules of the branch: {error}"))?;
        let rules = rules.rows.into_iter().filter_map(|row| match row.is {
            // One this release can't read is set aside, and concludes nothing.
            Value::Bytes(body) => Concluded::of(&DeductiveRule::decode(&body).ok()?),
            _ => None,
        });
        Ok(Schema {
            // Two that peers gave one name are told apart by nothing a flag
            // can say. The checker refuses a use of the name, and says so.
            concepts: read.into_values().flatten().collect(),
            rules: rules.collect(),
            heard: heard.collect(),
        })
    }

    /// With those `text` declares, as a document that isn't written yet.
    pub fn with(mut self, text: &str) -> Schema {
        for form in parse_document(text).trees {
            let form = match form {
                Syntax::Said(form, _) => *form,
                form => form,
            };
            if let Ok(claim) = Claim::read(&form) {
                self.concepts.push(Concept {
                    claim,
                    description: None,
                });
            }
        }
        self
    }

    fn claims(&self) -> Vec<Claim> {
        self.concepts.iter().map(|one| one.claim.clone()).collect()
    }

    fn info(&self, mut shape: Shape) -> ConceptInfo {
        shape.command = shape.alone.is_none() && !shape.made && self.heard.contains(&shape.full);
        let named = |name: &str| self.concepts.iter().find(|one| one.claim.name == name);
        let own = named(&shape.name);
        let entity = own.and_then(|own| StoredClaim::of(&own.claim).ok());
        let said = shape.fields.iter().filter_map(|field| {
            let said = named(field.claim.as_deref()?)?.description.clone()?;
            Some((field.name.clone(), said))
        });
        ConceptInfo {
            entity: entity.map_or_else(String::new, |own| own.this.to_string()),
            description: own.and_then(|own| own.description.clone()),
            said: said.collect(),
            shape,
        }
    }

    /// The concept `name` says: its short name, or the last part of a
    /// record's, `todo` for `tonk/todo`.
    pub fn find(&self, name: &str) -> Result<Option<ConceptInfo>, shape::ShapeError> {
        let found = shape::find(&self.claims(), &self.rules, name)?;
        Ok(found.map(|shape| self.info(shape)))
    }

    /// A name `text` declares that stands for another relation here.
    pub fn taken_by(&self, text: &str) -> Option<String> {
        let declared = Schema::default().with(text);
        let other = |one: &Concept| {
            let held = self.concepts.iter().map(|held| &held.claim);
            held.clone()
                .any(|held| held.name == one.claim.name && *held != one.claim)
        };
        let taken = declared.concepts.iter().find(|one| other(one));
        taken.map(|one| one.claim.name.clone())
    }

    /// Every concept but the fields of another and the views, which are
    /// listed with what they are of.
    pub fn list(&self) -> Vec<ConceptInfo> {
        let claims = self.claims();
        let shapes: Vec<Shape> = claims
            .iter()
            .filter(|claim| !draws(claim))
            .map(|claim| Shape::of(&claims, &self.rules, claim))
            .collect();
        let fields: BTreeSet<&str> = shapes
            .iter()
            .flat_map(|shape| &shape.fields)
            .filter_map(|field| field.claim.as_deref())
            .collect();
        let shapes = shapes.iter().filter(|shape| !fields.contains(&*shape.name));
        shapes.map(|shape| self.info(shape.clone())).collect()
    }

    /// The concepts that are the relation of a view, `todo-view/ui`.
    pub fn views(&self) -> impl Iterator<Item = &Claim> {
        let claims = self.concepts.iter().map(|one| &one.claim);
        claims.filter(|claim| draws(claim))
    }
}

/// Whether the values of `claim` are markup.
fn draws(claim: &Claim) -> bool {
    matches!(&claim.value, Type::Record(members)
        if matches!(&members[..], [(name, _)] if name == "html"))
}

/// Enumerate the concepts this space's author defined, returning a
/// slim per-concept summary. Those of the standard library and of the
/// CLI's own space-home recipe are filtered out; see
/// [`is_system_concept`].
///
/// The filter is presentational, not a scoping rule: a system concept
/// is still addressable by name through [`find_concept`], so
/// `tonk query member` keeps working while `tonk concept` stays
/// about the space's own vocabulary.
pub async fn list_concepts(site: &TonkSite) -> Result<Vec<ConceptSummary>> {
    let mut concepts = list_all_concepts(site).await?;
    concepts.retain(|concept| !is_system_concept(&concept.name));
    Ok(concepts)
}

/// Every concept on the branch: the author's own, plus those the standard
/// library seeds.
///
/// For callers that need to answer a question about a system concept
/// and list the author's in the same pass — `tonk status` reads the
/// `tonk/agents` claim and prints the author's concepts, and would
/// otherwise enumerate the branch twice.
pub async fn list_all_concepts(site: &TonkSite) -> Result<Vec<ConceptSummary>> {
    let infos = Schema::read(site).await?.list();
    let summary = |info: ConceptInfo| ConceptSummary {
        name: info.shape.name.clone(),
        fields: info
            .shape
            .fields
            .iter()
            .map(|field| field.name.clone())
            .collect(),
        field_specs: info.field_specs(),
        entity: info.entity,
        description: info.description,
    };
    Ok(infos.into_iter().map(summary).collect())
}

/// Compact schema orientation, without reading any concept's instances.
/// Full field descriptions and attribute identities belong to named `show`
/// and `show --notation`; `--all` expands the overview's concepts and fields.
pub fn render_overview(space: &str, concepts: &[ConceptSummary], all: bool) -> String {
    const CONCEPT_LIMIT: usize = 20;
    const FIELD_LIMIT: usize = 8;
    const DESCRIPTION_LIMIT: usize = 80;

    let mut visible: Vec<_> = concepts
        .iter()
        .filter(|concept| all || !is_system_concept(&concept.name))
        .collect();
    visible.sort_by(|a, b| a.name.cmp(&b.name));
    let mut out = format!("Space: {space}\n\nConcepts ({})\n", visible.len());
    let concept_limit = if all { usize::MAX } else { CONCEPT_LIMIT };
    let field_limit = if all { usize::MAX } else { FIELD_LIMIT };
    for concept in visible.iter().take(concept_limit) {
        let _ = write!(out, "  {}  ", concept.name);
        for (index, field) in concept.field_specs.iter().take(field_limit).enumerate() {
            if index > 0 {
                out.push_str(", ");
            }
            let many = if field.cardinality == "many" {
                "[]"
            } else {
                ""
            };
            let optional = if field.required { "" } else { "?" };
            let _ = write!(out, "{}: {}{many}{optional}", field.name, field.value_type);
        }
        if concept.field_specs.is_empty() {
            out.push_str("(no fields)");
        }
        if concept.field_specs.len() > field_limit {
            let _ = write!(
                out,
                ", ... {} more fields (tonk show {})",
                concept.field_specs.len() - field_limit,
                concept.name
            );
        }
        if let Some(description) = &concept.description {
            let description = description.split_whitespace().collect::<Vec<_>>().join(" ");
            if !description.is_empty() {
                out.push_str(" — ");
                out.extend(description.chars().take(DESCRIPTION_LIMIT));
                if description.chars().count() > DESCRIPTION_LIMIT {
                    out.push_str("...");
                }
            }
        }
        out.push('\n');
    }
    if visible.is_empty() {
        out.push_str("  No application concepts. Define one with tonk concept add.\n");
    }
    if visible.len() > concept_limit {
        let _ = writeln!(
            out,
            "  {} more concepts; use tonk show --all to see them.",
            visible.len() - concept_limit
        );
    }
    out.push_str("\n? = optional; [] = many\n\nInspect instances:  tonk query <concept> [--where FIELD=VALUE]\nInspect schema:     tonk show <concept>\nUpdate an instance: tonk assert <concept> <entity> --<field> <value>\nVerify:             check the write receipt; verified means a fresh local read matched.\nIf not verified:    tonk show <concept> <entity>\n");
    if !all && visible.len() < concepts.len() {
        out.push_str("\nRuntime concepts omitted; use tonk show --all to include them.\n");
    }
    out.push_str("Full schema export: tonk show --notation\n");
    out
}

/// The concepts of the branch as the notation that declares them, which
/// another branch takes as it is.
pub async fn render(site: &TonkSite) -> Result<String> {
    let schema = Schema::read(site).await?;
    let own = |one: &&Concept| !is_system_concept(&one.claim.name);
    let mut out =
        "; The rules of the space are not among these: `tonk export` copies them.\n".into();
    for concept in schema.concepts.iter().filter(own) {
        declare(&mut out, concept);
    }
    Ok(out)
}

/// The notation that declares `info` and each of its fields.
pub async fn render_one(site: &TonkSite, info: &ConceptInfo) -> Result<String> {
    let schema = Schema::read(site).await?;
    let mut names: BTreeSet<&str> = [&*info.shape.name].into();
    let fields = info.shape.fields.iter();
    names.extend(fields.filter_map(|field| field.claim.as_deref()));
    let mut out = String::new();
    for concept in &schema.concepts {
        if names.contains(&*concept.claim.name) {
            declare(&mut out, concept);
        }
    }
    Ok(out)
}

/// `concept` as the form that declares it.
fn declare(out: &mut String, concept: &Concept) {
    let claim = &concept.claim;
    let Claim { name, the, .. } = claim;
    // As the claim writes it, which says `(option …)` where a subject may
    // have no value; its type alone doesn't.
    let kind = claim.value_form().cloned();
    let kind = kind.unwrap_or_else(|| claim.value.form());
    let _ = write!(out, "(concept :{name} :the {the} :as {kind}");
    if let Some(description) = &concept.description {
        let _ = write!(out, " @description {}", quote(description));
    }
    out.push_str(")\n");
}

/// Find a concept by its name (see [`Schema::find`]).
pub async fn find_concept(site: &TonkSite, name: &str) -> Result<Option<ConceptInfo>> {
    Ok(Schema::read(site).await?.find(name)?)
}

/// Pull every name-publication claim and return a `target →
/// name` map. Used to recover bookmark names for attributes
/// (the built-in `attribute` concept descriptor doesn't carry
/// `name`).
///
/// Names are stored inverted under `db.name/referent`: each
/// anchor `&foo` publishes `(db.name/referent, id:foo,
/// <target-entity>)`. The *name* lives in the claim's subject as
/// `id:<name>`; the *target* is the value. We invert that mapping
/// here so callers can ask "what's this entity's display name?"
/// in one lookup.
pub(crate) async fn name_claims_by_entity(site: &TonkSite) -> Result<HashMap<Entity, String>> {
    let name_attr: dialog_corpus::Relation = "db.name/referent"
        .parse()
        .context("db.name/referent should be a valid attribute URI")?;
    let the_term: attribute::Relation = name_attr.into();
    let session = site.branch_to_read().await?;
    let claims: Vec<dialog_query::Claim> = session
        .handle()
        .query()
        .select(AttributeQuery::new(
            Term::from(the_term),
            Term::<Entity>::var("of"),
            Term::<dialog_query::Any>::var("is"),
            Term::<Vec<u8>>::blank(),
            None,
        ))
        .perform(&site.operator)
        .try_vec()
        .await
        .map_err(|e| anyhow!("db.name/referent query failed: {e:?}"))?;

    let mut out = HashMap::with_capacity(claims.len());
    for claim in claims {
        let Some(name) = claim.of.to_string().strip_prefix("id:").map(str::to_owned) else {
            continue;
        };
        if let dialog_corpus::Value::Entity(target) = claim.is {
            out.insert(target, name);
        }
    }
    Ok(out)
}

/// Whether `name` belongs to the runtime rather than to this space's
/// author: a concept of the standard library, or of the CLI's own
/// space-home recipe.
///
/// A fresh space carries some forty of these. Listing them alongside
/// the one concept an agent just defined — and pasting the same list
/// into every "no concept named X" error — buries the answer, so
/// every agent-facing surface filters on this.
pub fn is_system_concept(name: &str) -> bool {
    matches!(name, crate::authoring::SPACE_HOME | "space-home-view/ui")
        || crate::site::standard_library_declares_concept(name)
}

/// A value as the notation writes it.
pub(crate) fn value_to_notation(value: &dialog_corpus::Value) -> String {
    Syntax::Constant(value.clone()).to_string()
}
