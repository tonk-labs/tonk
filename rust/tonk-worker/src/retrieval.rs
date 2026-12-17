//! Search derived from a space's resolved Trails records. Only the source
//! records sync. Each browser can independently rebuild the same Dialog tree.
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
