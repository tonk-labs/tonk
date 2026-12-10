//! Rewriting a workspace as its current state alone.
//!
//! dialog keeps the tree nodes of every revision, so a workspace grows with
//! each save, and by more the bigger it is: an import of a few megabytes
//! of records leaves gigabytes of history. Compacting reads every entity's
//! current attributes, as the app reads them, and writes them into a new
//! data directory in a few large commits: the same workspace, without its
//! history. The server's key and its sign-in state move with it, so members
//! keep their sessions and write with the same keys.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::Path;

use anyhow::{Context, Result, ensure};
use dialog_corpus::Value;

use crate::store::{Attrs, Change, Store, entity, id_of};

/// Attributes that between them every kind of record carries one of.
/// Records found through them lead to the rest by the entities their
/// values name; attributes named at run time (`notion.cell/<property>`,
/// `notion.operation/<name>`) are read with the entity that holds them.
const ANCHORS: &[&str] = &[
    "notion.block/caption",
    "notion.block/checked",
    "notion.block/color",
    "notion.block/created",
    "notion.block/edited",
    "notion.block/icon",
    "notion.block/language",
    "notion.block/order",
    "notion.block/parent",
    "notion.block/text",
    "notion.block/trashed",
    "notion.block/type",
    "notion.block/url",
    "notion.board/item",
    "notion.board/key",
    "notion.board/target",
    "notion.comment/created",
    "notion.comment/resolved",
    "notion.comment/target",
    "notion.comment/text",
    "notion.database/inline",
    "notion.handoff/note",
    "notion.handoff/return",
    "notion.handoff/returned-at",
    "notion.handoff/returned-by",
    "notion.handoff/revision",
    "notion.handoff/shipped-at",
    "notion.handoff/shipped-by",
    "notion.handoff/spec",
    "notion.handoff/status",
    "notion.member/joined",
    "notion.member/key",
    "notion.member/kind",
    "notion.member/name",
    "notion.member/owner",
    "notion.member/removed",
    "notion.page/cover",
    "notion.page/cover-position",
    "notion.page/favorite",
    "notion.page/font",
    "notion.page/full-width",
    "notion.page/layout",
    "notion.page/locked",
    "notion.page/small-text",
    "notion.property/database",
    "notion.property/format",
    "notion.property/formula",
    "notion.property/name",
    "notion.property/options",
    "notion.property/order",
    "notion.property/relation",
    "notion.property/type",
    "notion.text.change/block",
    "notion.text.change/bytes",
    "notion.text/doc",
    "notion.text/heads",
    "notion.view/config",
    "notion.view/database",
    "notion.view/name",
    "notion.view/order",
    "notion.view/type",
    "notion.workspace/icon",
    "notion.workspace/name",
];

/// Facts per commit when writing the compacted workspace.
const CHUNK: usize = 20_000;

/// Files beside the repository that move with it.
const KEPT: &[&str] = &["peer.key", "credentials.json"];

pub struct Summary {
    pub entities: usize,
    pub facts: usize,
    pub commits: usize,
}

/// Every entity's current attributes, by id.
pub async fn current(store: &Store) -> Result<BTreeMap<String, Attrs>> {
    let mut seen = BTreeSet::new();
    let mut queue = VecDeque::new();
    for anchor in ANCHORS {
        for (id, _) in store.scan(anchor).await? {
            if seen.insert(id.clone()) {
                queue.push_back(id);
            }
        }
    }
    let mut out = BTreeMap::new();
    while let Some(id) = queue.pop_front() {
        let attrs = store.attrs(&id).await?;
        for value in attrs.values() {
            if let Value::Entity(target) = value
                && target.to_string().starts_with("urn:notion:")
            {
                let target = id_of(target);
                if seen.insert(target.clone()) {
                    queue.push_back(target);
                }
            }
        }
        if !attrs.is_empty() {
            out.insert(id, attrs);
        }
    }
    Ok(out)
}

/// Write the workspace at `from` into the new directory `to` as its
/// current state alone, and check that `to` reads back the same.
pub async fn compact(from: &str, to: &str) -> Result<Summary> {
    let target_dir = Path::new(to);
    ensure!(
        !target_dir.exists() || std::fs::read_dir(target_dir)?.next().is_none(),
        "{to} must be a new or empty directory"
    );
    let state = current(&Store::open(from).await?).await?;
    std::fs::create_dir_all(target_dir)?;
    for name in KEPT {
        let source = Path::new(from).join(name);
        if source.exists() {
            std::fs::copy(&source, target_dir.join(name))
                .with_context(|| format!("copying {name}"))?;
        }
    }
    let target = Store::open(to).await?;
    let mut changes = Vec::with_capacity(CHUNK);
    let mut facts = 0;
    let mut commits = 0;
    for (id, attrs) in &state {
        for (attribute, value) in attrs {
            changes.push(Change::Set(entity(id)?, attribute.clone(), value.clone()));
            facts += 1;
            if changes.len() >= CHUNK {
                target.commit_raw(std::mem::take(&mut changes)).await?;
                commits += 1;
            }
        }
    }
    if !changes.is_empty() {
        target.commit_raw(changes).await?;
        commits += 1;
    }
    let written = current(&target).await?;
    ensure!(
        written == state,
        "the compacted workspace does not read back the same: {} entities written, {} read",
        state.len(),
        written.len()
    );
    Ok(Summary {
        entities: state.len(),
        facts,
        commits,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch() -> String {
        let dir = std::env::temp_dir().join(format!("nd-compact-{}", crate::model::new_id()));
        dir.to_string_lossy().into_owned()
    }

    async fn count_files(dir: &str) -> usize {
        fn walk(path: &Path) -> usize {
            std::fs::read_dir(path)
                .map(|entries| {
                    entries
                        .flatten()
                        .map(|e| {
                            if e.path().is_dir() {
                                walk(&e.path())
                            } else {
                                1
                            }
                        })
                        .sum()
                })
                .unwrap_or(0)
        }
        walk(&Path::new(dir).join("workspace/archive"))
    }

    #[tokio::test]
    async fn it_keeps_the_current_state_and_drops_the_history() {
        let from = scratch();
        let store = Store::open(&from).await.unwrap();
        let page = entity("page1").unwrap();
        let child = entity("block1").unwrap();
        // Many small saves: history the current state does not need.
        for i in 0..40 {
            store
                .commit(vec![Change::Set(
                    page.clone(),
                    "notion.block/text".into(),
                    Value::String(format!("title {i}")),
                )])
                .await
                .unwrap();
        }
        store
            .commit(vec![
                Change::Set(
                    page.clone(),
                    "notion.block/type".into(),
                    Value::String("page".into()),
                ),
                Change::Set(
                    child.clone(),
                    "notion.block/parent".into(),
                    Value::Entity(page.clone()),
                ),
                // Named at run time, so found only through its entity.
                Change::Set(
                    child.clone(),
                    "notion.cell/abc".into(),
                    Value::String("cell".into()),
                ),
            ])
            .await
            .unwrap();
        std::fs::write(Path::new(&from).join("credentials.json"), b"{}").unwrap();
        drop(store);

        let before = current(&Store::open(&from).await.unwrap()).await.unwrap();
        let to = scratch();
        let summary = compact(&from, &to).await.unwrap();
        // Every entity, the text change log included, in one commit.
        assert_eq!(summary.entities, before.len());
        assert!(before.contains_key("page1") && before.contains_key("block1"));
        assert_eq!(summary.commits, 1);
        assert!(Path::new(&to).join("credentials.json").exists());
        assert_eq!(
            std::fs::read(Path::new(&to).join("peer.key")).unwrap(),
            std::fs::read(Path::new(&from).join("peer.key")).unwrap()
        );
        assert!(count_files(&to).await < count_files(&from).await);

        let compacted = Store::open(&to).await.unwrap();
        let attrs = compacted.attrs("block1").await.unwrap();
        assert_eq!(attrs["notion.cell/abc"], Value::String("cell".into()));
        assert_eq!(
            compacted.attrs("page1").await.unwrap()["notion.block/text"],
            Value::String("title 39".into())
        );
    }

    #[tokio::test]
    async fn it_refuses_a_directory_that_is_not_empty() {
        let from = scratch();
        Store::open(&from).await.unwrap();
        let to = scratch();
        std::fs::create_dir_all(&to).unwrap();
        std::fs::write(Path::new(&to).join("x"), b"x").unwrap();
        assert!(compact(&from, &to).await.is_err());
    }
}
