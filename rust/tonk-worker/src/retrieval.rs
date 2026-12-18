//! Search a shared corpus projection or derive a local fallback from resolved Trails records.
use dialog_capability::Subject;
use dialog_effects::{
    archive::prelude::ArchiveScope,
    storage::{Directory, Location},
};
use dialog_retrieval::{Id, Index, Passage, Profile};
use dialog_storage::{provider::IndexedDb, resource::Resource};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use wasm_bindgen::prelude::*;

#[derive(Deserialize)]
struct Page {
    id: String,
    title: String,
    url: String,
    body: String,
}
#[derive(Deserialize)]
struct Note {
    id: String,
    page: String,
    quote: String,
    comment: String,
}

#[derive(Serialize, Deserialize)]
struct Field {
    digest: String,
    page: String,
    kind: String,
}

#[derive(Serialize, Deserialize)]
struct Snapshot {
    root: [u8; 32],
    fields: BTreeMap<Id, Field>,
}

#[derive(Serialize)]
struct Hit {
    title: String,
    url: String,
    detail: String,
    kind: String,
}

fn field_id(entity: &str, kind: &str) -> Id {
    let hash = blake3::hash(format!("{entity}/{kind}").as_bytes());
    Id::from_be_bytes(hash.as_bytes()[..8].try_into().unwrap())
}

fn weight(kind: &str) -> f64 {
    match kind {
        "title" => 3.0,
        "comment" | "quote" => 2.0,
        _ => 1.0,
    }
}

fn snippet(text: &str, query: &str) -> String {
    let words: BTreeSet<_> = query
        .split(|c: char| !c.is_alphanumeric())
        .filter(|s| !s.is_empty())
        .map(str::to_lowercase)
        .collect();
    let mut offset = 0;
    for word in text.split_inclusive(|c: char| !c.is_alphanumeric()) {
        if words.contains(
            &word
                .trim_end_matches(|c: char| !c.is_alphanumeric())
                .to_lowercase(),
        ) {
            break;
        }
        offset += word.len();
    }
    let start = text[..offset]
        .char_indices()
        .rev()
        .nth(69)
        .map_or(0, |(i, _)| i);
    let mut excerpt: String = text[start..].chars().take(280).collect();
    if start + excerpt.len() < text.len() {
        excerpt.push('…');
    }
    if start > 0 {
        excerpt.insert(0, '…');
    }
    excerpt
}

/// Reconcile changed fields, or search the previous root directly when the
/// caller has verified the space revision is unchanged.
#[wasm_bindgen(js_name = searchPassages)]
pub async fn search_passages(
    space: String,
    pages: JsValue,
    notes: JsValue,
    snapshot: Option<String>,
    query: String,
    exclude: Option<String>,
    context: JsValue,
) -> Result<JsValue, JsError> {
    let subject: dialog_varsig::Did = space.parse()?;
    let catalog = ArchiveScope::new(Subject::from(subject)).index();
    let db = IndexedDb::open(&Location::new(
        Directory::Current,
        format!("trails-search-v1-{space}"),
    ))
    .await?;
    let (mut index, mut fields) = match snapshot {
        Some(json) => {
            let saved: Snapshot = serde_json::from_str(&json)?;
            (Index::open(catalog, saved.root.into()), saved.fields)
        }
        None => (Index::new(catalog), BTreeMap::new()),
    };
    let rebuild = !pages.is_undefined();
    if rebuild {
        let pages: Vec<Page> = serde_wasm_bindgen::from_value(pages)?;
        let notes: Vec<Note> = serde_wasm_bindgen::from_value(notes)?;
        let mut old = std::mem::take(&mut fields);
        let mut changes = BTreeMap::new();
        let mut add = |entity: &str, page: &str, kind: &str, text: String| -> Result<(), JsError> {
            if text.is_empty() {
                return Ok(());
            }
            let id = field_id(entity, kind);
            let digest = blake3::hash(text.as_bytes()).to_hex().to_string();
            if old.remove(&id).is_none_or(|f| f.digest != digest) {
                changes.insert(
                    id,
                    Some(Passage {
                        text,
                        vector: vec![],
                    }),
                );
            }
            if fields
                .insert(
                    id,
                    Field {
                        page: page.into(),
                        kind: kind.into(),
                        digest,
                    },
                )
                .is_some()
            {
                return Err(JsError::new("Duplicate search field identity"));
            }
            Ok(())
        };
        for p in pages {
            add(&p.id, &p.id, "title", p.title)?;
            add(&p.id, &p.id, "url", p.url)?;
            add(&p.id, &p.id, "body", p.body)?;
        }
        for n in notes {
            add(&n.id, &n.page, "quote", n.quote)?;
            add(&n.id, &n.page, "comment", n.comment)?;
        }
        changes.extend(old.into_keys().map(|id| (id, None)));
        let profile = Profile {
            model: [0; 32],
            dimensions: 0,
        };
        index = index
            .apply(&db, profile, changes)
            .await
            .map_err(|e| JsError::new(&e.to_string()))?;
    }
    let related = !context.is_undefined();
    let query = if related {
        let (title, body): (String, String) = serde_wasm_bindgen::from_value(context)?;
        dialog_retrieval::page_keywords(&title, &body)
    } else {
        query
    };
    let mut results = vec![];
    if !query.trim().is_empty() {
        let mut hits = if related {
            index.similar(&db, &query, fields.len()).await
        } else {
            index.lexical(&db, &query, fields.len()).await
        }
        .map_err(|e| JsError::new(&e.to_string()))?;
        for (id, score) in &mut hits {
            *score *= weight(
                &fields
                    .get(id)
                    .ok_or_else(|| JsError::new("Stale search snapshot"))?
                    .kind,
            );
        }
        hits.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
        let mut seen = BTreeSet::new();
        let read = async |id| -> Result<String, JsError> {
            Ok(index
                .passage(&db, id)
                .await
                .map_err(|e| JsError::new(&e.to_string()))?
                .map(|p| p.text)
                .unwrap_or_default())
        };
        for (id, _) in hits {
            let field = &fields[&id];
            if (related && field.kind == "url") || !seen.insert(&field.page) {
                continue;
            }
            let url = read(field_id(&field.page, "url")).await?;
            if url.is_empty() || Some(&url) == exclude.as_ref() {
                continue;
            }
            let title = read(field_id(&field.page, "title")).await?;
            let detail = snippet(&read(id).await?, &query);
            results.push(Hit {
                url,
                title,
                detail,
                kind: field.kind.clone(),
            });
            if results.len() == if related { 5 } else { 30 } {
                break;
            }
        }
    }
    let saved = if rebuild {
        Some(serde_json::to_string(&Snapshot {
            root: *index.root().as_bytes(),
            fields,
        })?)
    } else {
        None
    };
    Ok(serde_wasm_bindgen::to_value(&(saved, results))?)
}

use crate::worker::TonkState;
use anyhow::{Context as _, ensure};
use dialog_corpus::history::{History, TreeHistory, Version};
use dialog_corpus::{
    Selector,
    tree::{Corpus, CorpusExt, spill_cache},
};
use dialog_retrieval::replica::{Edits, Projection, Replica};
use futures_util::TryStreamExt;

fn namespace() -> [u8; 32] {
    *blake3::hash(b"xyz.tonk.trails/lexical/2:page-title-url-body:note-quote-comment").as_bytes()
}

#[derive(Serialize, Deserialize)]
struct Locator {
    entity: String,
    page: String,
    kind: String,
}

fn corpus(branch: &dialog_repository::Branch, revision: &dialog_corpus::Revision) -> Corpus {
    Corpus::at(
        ArchiveScope::new(branch.subject()).index(),
        (*revision.tree.hash()).into(),
    )
}

/// A save replaces at most one page and adds at most one annotation.
/// Before accepting an older seal, check every intervening revision on
/// this immutable tree. A merge or any other Trails write needs a rebuild.
async fn covered(
    tree: &Corpus,
    state: &TonkState,
    mut current: Version,
    sealed: Version,
    page: Option<&str>,
    note: Option<&str>,
) -> anyhow::Result<bool> {
    let history = TreeHistory::new(tree.clone(), &state.operator);
    for _ in 0..16 {
        let Some(record) = history.revision_record(&current).await? else {
            return Ok(false);
        };
        let [parent] = record.parents.as_slice() else {
            return Ok(false);
        };
        let changes = history.select(current);
        futures_util::pin_mut!(changes);
        while let Some((_, change)) = changes.try_next().await? {
            let claim = change.claim();
            let allowed = match claim.the.domain() {
                "xyz.tonk.trail-page" => page,
                "xyz.tonk.trail-note" => note,
                _ => continue,
            };
            if allowed != Some(claim.of.as_str()) {
                return Ok(false);
            }
        }
        current = *parent;
        if current == sealed {
            return Ok(true);
        }
    }
    Ok(false)
}

#[derive(Deserialize)]
struct Save {
    tree: [u8; 32],
    previous: Option<Page>,
    page: Page,
    note: Option<Note>,
}

pub(crate) async fn patch(state: &TonkState, space: &str, save: JsValue) -> anyhow::Result<bool> {
    let Save {
        tree: source,
        previous,
        page,
        note,
    } = serde_wasm_bindgen::from_value(save).map_err(|e| anyhow::anyhow!("{e}"))?;
    let line = state.reactor.repository(space).branch("main");
    let session = line.acquire(&state.operator).await?;
    let branch = session.handle();
    let head = branch.revision().context("missing search source")?;
    if *head.tree.hash() != source {
        return Ok(false);
    }
    let tree = corpus(branch, &head);
    if Replica::open(namespace(), &head, &tree, &state.operator)
        .await?
        .is_some()
    {
        return Ok(true);
    }
    let mut edits = Edits::default();
    let old = previous.as_ref();
    ensure!(old.is_none_or(|p| p.id == page.id), "changed page identity");
    for (kind, before, after) in [
        ("title", old.map(|p| &p.title), &page.title),
        ("url", old.map(|p| &p.url), &page.url),
        ("body", old.map(|p| &p.body), &page.body),
    ] {
        change(
            &mut edits,
            &page.id,
            &page.id,
            kind,
            before.map(String::as_str),
            after,
        )?;
    }
    if let Some(n) = &note {
        ensure!(n.page == page.id, "annotation belongs to another page");
        change(&mut edits, &n.id, &page.id, "quote", None, &n.quote)?;
        change(&mut edits, &n.id, &page.id, "comment", None, &n.comment)?;
    }
    let Some(publication) = edits
        .prepare(namespace(), &head, &tree, &state.operator, |sealed| {
            covered(
                &tree,
                state,
                head.version(),
                sealed,
                Some(&page.id),
                note.as_ref().map(|n| n.id.as_str()),
            )
        })
        .await?
    else {
        return Ok(false);
    };
    branch
        .publish_search(publication)
        .perform(&state.operator)
        .await?;
    Ok(true)
}

fn change<'a>(
    edits: &mut Edits<'a>,
    entity: &str,
    page: &str,
    kind: &str,
    before: Option<&'a str>,
    after: &'a str,
) -> anyhow::Result<()> {
    let before = before.filter(|s| !s.is_empty());
    let next = if after.is_empty() {
        None
    } else {
        Some((after, locator(entity, page, kind)?))
    };
    edits.change(field_id(entity, kind), before, next)
}

fn locator(entity: &str, page: &str, kind: &str) -> anyhow::Result<Vec<u8>> {
    Ok(serde_json::to_vec(&Locator {
        entity: entity.into(),
        page: page.into(),
        kind: kind.into(),
    })?)
}

pub(crate) async fn publish(
    state: &TonkState,
    space: &str,
    source: JsValue,
    pages: JsValue,
    notes: JsValue,
) -> anyhow::Result<()> {
    let source: [u8; 32] =
        serde_wasm_bindgen::from_value(source).map_err(|e| anyhow::anyhow!("{e}"))?;
    let pages: Vec<Page> =
        serde_wasm_bindgen::from_value(pages).map_err(|e| anyhow::anyhow!("{e}"))?;
    let notes: Vec<Note> =
        serde_wasm_bindgen::from_value(notes).map_err(|e| anyhow::anyhow!("{e}"))?;
    let line = state.reactor.repository(space).branch("main");
    let session = line.acquire(&state.operator).await?;
    let branch = session.handle();
    let head = branch.revision().context("missing search source")?;
    ensure!(
        *head.tree.hash() == source,
        "space changed while reading search fields"
    );
    let tree = corpus(branch, &head);
    if Replica::open(namespace(), &head, &tree, &state.operator)
        .await?
        .is_some()
    {
        return Ok(());
    }
    let mut projection = Projection::default();
    let mut add = |entity: &str, page: &str, kind: &str, text: &str| -> anyhow::Result<()> {
        if !text.is_empty() {
            projection.add(field_id(entity, kind), text, locator(entity, page, kind)?)?;
        }
        Ok(())
    };
    for p in pages {
        add(&p.id, &p.id, "title", &p.title)?;
        add(&p.id, &p.id, "url", &p.url)?;
        add(&p.id, &p.id, "body", &p.body)?;
    }
    for n in notes {
        add(&n.id, &n.page, "quote", &n.quote)?;
        add(&n.id, &n.page, "comment", &n.comment)?;
    }
    let changes = projection
        .prepare(namespace(), &head, &tree, &state.operator)
        .await?;
    branch
        .publish_search(changes)
        .perform(&state.operator)
        .await?;
    Ok(())
}

// Keep locator reads and source text on the very same immutable tree, even
// if the account's background sync advances the live branch during a query.
async fn field(tree: &Corpus, state: &TonkState, id: &str, kind: &str) -> anyhow::Result<String> {
    let concept = match kind {
        "title" | "url" | "body" => "trail-page",
        "quote" | "comment" => "trail-note",
        _ => anyhow::bail!("unknown search field"),
    };
    let selector = Selector::new()
        .the(format!("xyz.tonk.{concept}/{kind}").parse()?)
        .of(id.parse()?);
    let rows = tree
        .clone()
        .scan(state.operator.clone(), spill_cache(), selector);
    futures_util::pin_mut!(rows);
    let value = rows
        .try_next()
        .await?
        .context("missing search field")?
        .value()?;
    ensure!(rows.try_next().await?.is_none(), "ambiguous search field");
    Ok(String::try_from(value)?)
}

pub(crate) async fn shared(
    state: &TonkState,
    space: &str,
    query: String,
    exclude: Option<String>,
    context: JsValue,
) -> anyhow::Result<JsValue> {
    let line = state.reactor.repository(space).branch("main");
    let session = line.acquire(&state.operator).await?;
    let branch = session.handle();
    let Some(head) = branch.revision() else {
        return Ok(JsValue::UNDEFINED);
    };
    let tree = corpus(branch, &head);
    let unchanged = |sealed| covered(&tree, state, head.version(), sealed, None, None);
    let Some(index) =
        Replica::open_with(namespace(), &head, &tree, &state.operator, unchanged).await?
    else {
        return Ok(JsValue::UNDEFINED);
    };
    let related = !context.is_undefined();
    let query = if related {
        let (title, body): (String, String) =
            serde_wasm_bindgen::from_value(context).map_err(|e| anyhow::anyhow!("{e}"))?;
        dialog_retrieval::page_keywords(&title, &body)
    } else {
        query
    };
    let limit = if related { 5 } else { 30 };
    let mut winners = BTreeMap::new();
    // No field can multiply its score by more than three. Once even a
    // title cannot enter the top pages, stop hydrating locators.
    for (id, raw) in index.search(&query, usize::MAX, related).await? {
        if winners.len() > limit && winners.values().all(|(score, _, _)| *score > raw * 3.) {
            break;
        }
        let loc: Locator = serde_json::from_slice(&index.locator(id).await?)?;
        ensure!(
            field_id(&loc.entity, &loc.kind) == id,
            "invalid field locator"
        );
        if related && loc.kind == "url" {
            continue;
        }
        let score = raw * weight(&loc.kind);
        let rank = (score, std::cmp::Reverse(id));
        if winners
            .get(&loc.page)
            .is_none_or(|(s, i, _)| rank > (*s, *i))
        {
            winners.insert(loc.page.clone(), (score, rank.1, loc));
        }
        if winners.len() > limit + 1 {
            let key = winners
                .iter()
                .min_by(|a, b| a.1.0.total_cmp(&b.1.0).then(a.1.1.cmp(&b.1.1)))
                .unwrap()
                .0
                .clone();
            winners.remove(&key);
        }
    }
    let mut ranked: Vec<_> = winners.into_values().collect();
    ranked.sort_by(|a, b| b.0.total_cmp(&a.0).then(b.1.cmp(&a.1)));
    let mut hits = Vec::new();
    for (_, _, loc) in ranked {
        let url = field(&tree, state, &loc.page, "url").await?;
        if Some(&url) == exclude.as_ref()
            || !(url.starts_with("https://") || url.starts_with("http://"))
        {
            continue;
        }
        let title = field(&tree, state, &loc.page, "title").await?;
        let text = field(&tree, state, &loc.entity, &loc.kind).await?;
        hits.push(Hit {
            url,
            title,
            detail: snippet(&text, &query),
            kind: loc.kind,
        });
        if hits.len() == limit {
            break;
        }
    }
    serde_wasm_bindgen::to_value(&hits).map_err(|e| anyhow::anyhow!("{e}"))
}
