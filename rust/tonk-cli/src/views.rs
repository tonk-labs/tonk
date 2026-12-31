//! `tonk view` — the views of the active branch, and what `tonk show` says of
//! one, or of an entity.
//!
//! A view is a relation whose values are markup, `todo-view/ui`, and a rule
//! that concludes it. `tonk view add` writes both.

use std::collections::HashMap;
use std::collections::hash_map::Entry;

use anyhow::{Context, Result, anyhow};
use dialog_corpus::{Entity, Relation, Value};
use dialog_query::{AttributeQuery, Output as _, Term, attribute};

use crate::schema::{Schema, is_system_concept};
use crate::site::TonkSite;

/// One row of `tonk view`.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ViewSummary {
    /// Its relation: `todo-view/ui`.
    pub name: String,
    /// What it draws, `todo`: the last part of the concept's name.
    pub model: String,
    /// Which view of it: `ui`, `directory`, `label` or `title`, or a name of
    /// the author's.
    pub facet: String,
    /// The relation in full: `xyz.tonk.todo.view/ui`.
    pub relation: String,
    /// The rules that draw it. More than one are drawn beside each other.
    pub rules: Vec<Entity>,
}

/// The views of the branch but those of the standard library.
pub async fn list(site: &TonkSite) -> Result<Vec<ViewSummary>> {
    let schema = Schema::read(site).await?;
    let mut views = Vec::new();
    for claim in schema.views().filter(|view| !is_system_concept(&view.name)) {
        let (own, facet) = claim.name.split_once('/').unwrap_or((&claim.name, ""));
        views.push(ViewSummary {
            name: claim.name.clone(),
            model: own.strip_suffix("-view").unwrap_or(own).into(),
            facet: facet.into(),
            relation: claim.the.clone(),
            rules: rules_of(site, &claim.the).await?,
        });
    }
    Ok(views)
}

/// The view `name` says: `todo-view/ui`.
pub async fn describe(site: &TonkSite, name: &str) -> Result<Option<ViewSummary>> {
    let name = name.trim_start_matches(':');
    let views = list(site).await?;
    Ok(views.into_iter().find(|view| view.name == name))
}

/// The rules in force that conclude `relation`, `xyz.tonk.todo.view/ui`.
pub async fn rules_of(site: &TonkSite, relation: &str) -> Result<Vec<Entity>> {
    let on: Entity = format!("on:{relation}")
        .parse()
        .map_err(|e| anyhow!("{relation} is no relation: {e:?}"))?;
    let claims = claims_for_attribute(site, "dialog.rule/derives").await?;
    let concluded = claims
        .into_iter()
        .filter(|claim| claim.is == Value::Entity(on.clone()));
    let mut rules: Vec<Entity> = concluded.map(|claim| claim.of).collect();
    rules.sort();
    rules.dedup();
    Ok(rules)
}

/// Select every current claim under one attribute URI.
pub(crate) async fn claims_for_attribute(
    site: &TonkSite,
    uri: &str,
) -> Result<Vec<dialog_query::Claim>> {
    let the: Relation = uri
        .parse()
        .map_err(|e| anyhow!("{uri} should be a valid attribute URI: {e:?}"))?;
    let the_term: attribute::Relation = the.into();
    let session = site.branch_to_read().await?;
    session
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
        .map_err(|e| anyhow!("{uri} enumeration failed: {e:?}"))
}

/// Pull every name-publication claim and return a `target →
/// name` map. Done as one branch query — bulk faster than
/// per-entity lookups and avoids N+1 round trips against a large
/// branch.
///
/// Names are stored inverted under the `db.name/referent`
/// relation: each anchor `&foo` publishes
/// `(db.name/referent, id:foo, <target-entity>)`. The *name*
/// lives in the claim's subject as `id:<name>`; the *target* is
/// the value. We invert that mapping here so callers can ask
/// "what's this entity's display name?" with one lookup.
pub async fn names_by_entity(site: &TonkSite) -> Result<HashMap<Entity, String>> {
    name_claims_by_entity(site).await
}

async fn name_claims_by_entity(site: &TonkSite) -> Result<HashMap<Entity, String>> {
    let name_attr: Relation = "db.name/referent"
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
        let Some(name) = name_from_id_entity(&claim.of) else {
            continue;
        };
        if let Value::Entity(target) = claim.is {
            // The relation is many-to-one — `space:home`, for one,
            // answers to both `space-home` and the `tonk/space` alias —
            // so inverting it has to pick. Take the lexicographically
            // first, which at least makes the listing reproducible
            // instead of leaving it to claim order.
            match out.entry(target) {
                Entry::Occupied(mut held) if name < *held.get() => {
                    held.insert(name);
                }
                Entry::Occupied(_) => {}
                Entry::Vacant(slot) => {
                    slot.insert(name);
                }
            }
        }
    }
    Ok(out)
}

/// Strip the `id:` scheme prefix from a name-publishing entity.
/// `id:foo` → `Some("foo")`; anything else → `None`.
fn name_from_id_entity(entity: &Entity) -> Option<String> {
    entity.to_string().strip_prefix("id:").map(str::to_owned)
}

/// Look up the entity bound to a `db.meta/name` bookmark on
/// the local branch. `Ok(None)` when nothing matches. Resolves a
/// positional name argument into an entity URI. Delegates to
/// `tonk_schema::concept::lookup_named_entity`, the canonical
/// name→entity helper.
pub async fn entity_for_name(site: &TonkSite, name: &str) -> Result<Option<Entity>> {
    let session = site.branch_to_read().await?;
    tonk_schema::concept::lookup_named_entity(name, session.handle(), &site.operator)
        .await
        .map_err(|e| anyhow!("name lookup failed for {name}: {e:?}"))
}

/// One current fact carried by an entity, for `tonk show <entity>`.
#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EntityFact {
    /// Attribute URI.
    pub attribute: String,
    /// The value, as notation writes it.
    pub value: String,
}

/// Resolve an entity URI or bookmark and enumerate every current fact on it.
pub async fn facts_for_entity(
    site: &TonkSite,
    reference: &str,
) -> Result<Option<(Entity, Vec<EntityFact>)>> {
    let entity = match reference.parse::<Entity>() {
        Ok(entity) => Some(entity),
        Err(_) => entity_for_name(site, reference).await?,
    };
    let Some(entity) = entity else {
        return Ok(None);
    };
    let session = site.branch_to_read().await?;
    let claims: Vec<dialog_query::Claim> = session
        .handle()
        .query()
        .select(AttributeQuery::new(
            Term::<attribute::Relation>::var("the"),
            Term::from(entity.clone()),
            Term::<dialog_query::Any>::var("is"),
            Term::<Vec<u8>>::blank(),
            None,
        ))
        .perform(&site.operator)
        .try_vec()
        .await
        .map_err(|e| anyhow!("fact lookup for entity {entity} failed: {e:?}"))?;
    let mut facts: Vec<_> = claims
        .into_iter()
        .map(|claim| EntityFact {
            attribute: claim.the.to_string(),
            value: crate::schema::value_to_notation(&claim.is),
        })
        .collect();
    facts.sort_by(|a, b| a.attribute.cmp(&b.attribute).then(a.value.cmp(&b.value)));
    Ok(Some((entity, facts)))
}
