//! `tonk element` — enumerate the custom elements defined on the
//! local branch.
//!
//! An element is an entity, `tonk:element/tally-box`, and its tag is a name
//! that refers to it: `(id:tally-box :name/referent tonk:element/tally-box)`.
//! Each of its methods is a fact of its own, `(tonk:element/tally-box
//! :element/method {"connected" "(self) => …"})`, stored under
//! `xyz.tonk.element.method/connected`, so changing one leaves the others.

use std::collections::BTreeMap;

use anyhow::{Result, anyhow};
use dialog_corpus::{Entity, Relation, Value};
use dialog_query::{AttributeQuery, Output as _, Term, attribute};
use futures_util::future::try_join_all;

use crate::site::TonkSite;

/// One row of `tonk element`.
#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ElementSummary {
    /// The custom element it defines: the name that refers to it.
    pub tag: String,
    /// The entity its methods are said of.
    pub entity: Entity,
    /// The names of its methods, sorted — the lifecycle hooks and any custom
    /// ones.
    pub methods: Vec<String>,
}

/// The domain an element's `field` is stored in, a fact for each entry.
fn domain(field: &str) -> String {
    format!("xyz.tonk.element.{field}/")
}

/// Every element a name on the branch refers to, by its tag. One that no name
/// refers to is found by no page.
pub async fn list(site: &TonkSite) -> Result<Vec<ElementSummary>> {
    let names = crate::views::names_by_entity(site).await?;
    let read = names.into_iter().map(|(entity, tag)| async move {
        let methods = entries(site, &entity, "method")
            .await?
            .into_keys()
            .collect();
        anyhow::Ok(ElementSummary {
            tag,
            entity,
            methods,
        })
    });
    let mut out = try_join_all(read).await?;
    out.retain(|element| !element.methods.is_empty());
    out.sort_by(|a, b| a.tag.cmp(&b.tag).then_with(|| a.entity.cmp(&b.entity)));
    Ok(out)
}

/// The methods currently bound to `tag`, as `(key, source)` pairs in
/// key order. Empty when the tag names nothing.
pub async fn methods_of(site: &TonkSite, tag: &str) -> Result<Vec<(String, String)>> {
    entries_of(site, tag, "method").await
}

/// The attribute defaults currently bound to `tag`, as `(name, value)`
/// pairs in name order. Empty when the tag names nothing, and equally
/// when it names an element that declares no defaults — which is most
/// of them, and is not an error.
pub async fn attributes_of(site: &TonkSite, tag: &str) -> Result<Vec<(String, String)>> {
    entries_of(site, tag, "attribute").await
}

/// The entries of `field` (`method`, `attribute`, `getter` or `setter`) of
/// the element `tag` refers to, in key order.
pub async fn entries_of(site: &TonkSite, tag: &str, field: &str) -> Result<Vec<(String, String)>> {
    let Some(entity) = crate::views::entity_for_name(site, tag).await? else {
        return Ok(Vec::new());
    };
    Ok(entries(site, &entity, field).await?.into_iter().collect())
}

/// The entries of `field` said of `entity`.
async fn entries(
    site: &TonkSite,
    entity: &Entity,
    field: &str,
) -> Result<BTreeMap<String, String>> {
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
        .map_err(|e| anyhow!("read the {field}s of {entity}: {e:?}"))?;
    let domain = domain(field);
    let entry = |claim: dialog_query::Claim| {
        let the: Relation = claim.the.into();
        let key = the.as_str().strip_prefix(&domain)?.to_string();
        match claim.is {
            Value::String(text) => Some((key, text)),
            _ => None,
        }
    };
    Ok(claims.into_iter().filter_map(entry).collect())
}
