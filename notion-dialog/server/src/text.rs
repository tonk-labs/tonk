//! How a block's text is kept, chosen by `NOTION_TEXT_STORE` (`am-changes`
//! unless set).
//!
//! `notion.block/text` always holds the text, so reads, search and version
//! history do not change. What differs is what a save typed against an
//! older version does:
//!
//! - `plain`: the last save wins.
//! - `rebase`: the save carries the text it started from; its edits are
//!   merged character by character into the current text. Nothing more is
//!   stored.
//! - `am-changes`: each block's text is an Automerge document. A save names
//!   the heads it was typed against and is merged there. Each change is
//!   stored as one fact.
//! - `am-doc`: the same document, stored as its whole saved bytes on the
//!   block, replaced on every save.

use std::collections::HashMap;
use std::str::FromStr;

use anyhow::{Context, Result, anyhow};
use automerge::transaction::{CommitOptions, Transactable as _};
use automerge::{
    ActorId, AutoCommit, Change as AmChange, ChangeHash, ObjId, ObjType, ROOT, ReadDoc,
};
use dialog_corpus::Value;

/// The heads a block's document is at, comma separated.
pub const HEADS: &str = "notion.text/heads";
/// The whole saved document (`am-doc`).
pub const DOC: &str = "notion.text/doc";
/// The block an Automerge change belongs to (`am-changes`).
pub const CHANGE_BLOCK: &str = "notion.text.change/block";
/// An Automerge change's bytes (`am-changes`).
pub const CHANGE_BYTES: &str = "notion.text.change/bytes";
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Plain,
    Rebase,
    AmChanges,
    AmDoc,
}

impl Mode {
    pub fn from_env() -> Self {
        match std::env::var("NOTION_TEXT_STORE").as_deref() {
            Ok("plain") => Mode::Plain,
            Ok("rebase") => Mode::Rebase,
            Ok("am-doc") => Mode::AmDoc,
            _ => Mode::AmChanges,
        }
    }

    pub fn automerge(self) -> bool {
        matches!(self, Mode::AmChanges | Mode::AmDoc)
    }
}

/// A block's document, and the heads last committed to dialog.
pub struct Doc {
    pub doc: AutoCommit,
    text: ObjId,
    persisted: Vec<ChangeHash>,
}

impl Doc {
    /// A new document holding `text`, as `block`'s first change. Every
    /// replica that starts `block` from the same text makes the same change,
    /// so their documents share it; the actor and time are fixed for that.
    /// Later edits are made under an actor of this document's own.
    pub fn new(block: &str, text: &str) -> Result<Self> {
        let mut doc = AutoCommit::new()
            .with_actor(ActorId::from(format!("notion-dialog/{block}").into_bytes()));
        let obj = doc.put_object(ROOT, "text", ObjType::Text)?;
        doc.update_text(&obj, text)?;
        doc.commit_with(CommitOptions::default().with_time(0));
        doc.set_actor(ActorId::random());
        Ok(Self {
            doc,
            text: obj,
            persisted: Vec::new(),
        })
    }

    pub fn from_changes(changes: Vec<Vec<u8>>) -> Result<Self> {
        let mut doc = AutoCommit::new();
        let changes = changes
            .into_iter()
            .map(|bytes| AmChange::from_bytes(bytes).map_err(|e| anyhow!("{e}")))
            .collect::<Result<Vec<_>>>()?;
        doc.apply_changes(changes)?;
        Self::loaded(doc)
    }

    pub fn load(bytes: &[u8]) -> Result<Self> {
        Self::loaded(AutoCommit::load(bytes)?)
    }

    fn loaded(mut doc: AutoCommit) -> Result<Self> {
        let (_, text) = doc.get(ROOT, "text")?.context("document has no text")?;
        let persisted = doc.get_heads();
        Ok(Self {
            doc,
            text,
            persisted,
        })
    }

    pub fn text(&self) -> Result<String> {
        Ok(self.doc.text(&self.text)?)
    }

    pub fn heads(&mut self) -> Vec<ChangeHash> {
        self.doc.get_heads()
    }

    /// The text as it was at `heads`; no heads name the first change.
    pub fn text_at(&mut self, heads: &[ChangeHash]) -> Result<String> {
        let first;
        let heads = if heads.is_empty() {
            first = self.first_heads()?;
            first.as_slice()
        } else {
            heads
        };
        Ok(self.doc.text_at(&self.text, heads)?)
    }

    /// Replace the text at the current heads.
    pub fn set(&mut self, text: &str) -> Result<()> {
        if self.text()? != text {
            self.doc.update_text(&self.text, text)?;
            self.doc.commit();
        }
        Ok(())
    }

    /// Apply `text`, typed against `base`, and merge it into the current
    /// document. Answers the heads of the writer's own line: the version
    /// `text` is, which their next save is typed against. Heads this
    /// document does not hold are refused. No heads name the document's
    /// first change: the text as it was before any save was merged.
    pub fn merge_at(&mut self, base: &[ChangeHash], text: &str) -> Result<Vec<ChangeHash>> {
        let first;
        let base = if base.is_empty() {
            first = self.first_heads()?;
            first.as_slice()
        } else {
            base
        };
        if base == self.doc.get_heads().as_slice() {
            profile::time("edit", || self.set(text))?;
            return Ok(self.doc.get_heads());
        }
        self.edit_isolated(base, text)
    }

    /// Make the edit against `base` in the document itself, as a change that
    /// depends on `base` alone, then read the merged document again.
    fn edit_isolated(&mut self, base: &[ChangeHash], text: &str) -> Result<Vec<ChangeHash>> {
        if let Some(missing) = base
            .iter()
            .find(|h| self.doc.get_change_by_hash(h).is_none())
        {
            return Err(anyhow!("unknown version {missing}"));
        }
        let actor = self.doc.get_actor().clone();
        profile::time("isolate", || self.doc.isolate(base));
        let own = (|| -> Result<Vec<ChangeHash>> {
            if self.doc.text(&self.text)? == text {
                return Ok(base.to_vec());
            }
            self.doc.set_actor(ActorId::random());
            profile::time("edit", || -> Result<_> {
                self.doc.update_text(&self.text, text)?;
                Ok(self.doc.commit())
            })
            .map(|hash| hash.map_or_else(|| base.to_vec(), |h| vec![h]))
        })();
        profile::time("integrate", || self.doc.integrate());
        self.doc.set_actor(actor);
        own
    }

    pub fn first_heads(&mut self) -> Result<Vec<ChangeHash>> {
        let first = self.doc.get_changes(&[]);
        let first = first.first().context("document has no changes")?;
        Ok(vec![first.hash()])
    }

    /// The changes made since the last commit to dialog.
    pub fn unpersisted(&mut self) -> Vec<AmChange> {
        let persisted = self.persisted.clone();
        self.doc.get_changes(&persisted)
    }

    pub fn mark_persisted(&mut self) {
        self.persisted = self.doc.get_heads();
    }
}

pub fn heads_string(heads: &[ChangeHash]) -> String {
    heads
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(",")
}

pub fn parse_heads(text: &str) -> Result<Vec<ChangeHash>> {
    text.split(',')
        .filter(|h| !h.is_empty())
        .map(|h| ChangeHash::from_str(h).map_err(|e| anyhow!("bad head {h}: {e}")))
        .collect()
}

/// Merge `mine` and `theirs`, both edited from `base`, character by
/// character. Used by `rebase`; nothing is kept.
pub fn three_way(base: &str, theirs: &str, mine: &str) -> Result<String> {
    let t = std::time::Instant::now();
    let out = three_way_inner(base, theirs, mine);
    profile::add("three_way", t);
    out
}

fn three_way_inner(base: &str, theirs: &str, mine: &str) -> Result<String> {
    if base == theirs {
        return Ok(mine.to_owned());
    }
    if base == mine {
        return Ok(theirs.to_owned());
    }
    let mut doc = Doc::new("", base)?;
    let mut fork = doc.doc.fork();
    fork.set_actor(ActorId::random());
    fork.update_text(&doc.text, mine)?;
    fork.commit();
    doc.set(theirs)?;
    doc.doc.merge(&mut fork)?;
    doc.text()
}

/// Elapsed time per stage of a save, collected only when switched on (by
/// the benchmark harness).
pub mod profile {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Instant;

    pub static ON: AtomicBool = AtomicBool::new(false);
    static STAGES: Mutex<Vec<(&'static str, f64)>> = Mutex::new(Vec::new());

    pub fn add(stage: &'static str, since: Instant) {
        if ON.load(Ordering::Relaxed) {
            let ms = since.elapsed().as_secs_f64() * 1000.0;
            STAGES.lock().unwrap().push((stage, ms));
        }
    }

    pub fn time<T>(stage: &'static str, f: impl FnOnce() -> T) -> T {
        let t = Instant::now();
        let out = f();
        add(stage, t);
        out
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn drain() -> Vec<(&'static str, f64)> {
        std::mem::take(&mut *STAGES.lock().unwrap())
    }
}

/// Documents already read, by block id.
#[derive(Default)]
pub struct Docs {
    pub open: HashMap<String, Doc>,
    /// The text edits made since they were last taken, in order.
    pub steps: Vec<Step>,
}

/// One edit to a block's text: the version it was typed on and the
/// version it made, on the writer's own line. Undoing it makes the reverse
/// edit on that line, so edits merged in since are kept.
#[derive(Debug, Clone)]
pub struct Step {
    pub block: String,
    pub before: Vec<ChangeHash>,
    pub after: Vec<ChangeHash>,
}

pub fn bytes(value: Option<&Value>) -> Option<&[u8]> {
    match value {
        Some(Value::Bytes(b)) => Some(b),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_starts_a_block_the_same_way_on_every_replica() {
        let mut a = Doc::new("para", "The quick brown fox").unwrap();
        let mut b = Doc::new("para", "The quick brown fox").unwrap();
        assert_eq!(a.doc.get_heads(), b.doc.get_heads());
        // Another block with the same text starts with a change of its own,
        // so the two never share a change entity.
        let mut other = Doc::new("other", "The quick brown fox").unwrap();
        assert_ne!(a.doc.get_heads(), other.doc.get_heads());
    }

    #[test]
    fn it_keeps_both_replicas_edits_to_a_block_they_each_started() {
        let mut a = Doc::new("para", "The quick brown fox").unwrap();
        let mut b = Doc::new("para", "The quick brown fox").unwrap();
        // Later edits are made under an actor of each replica's own.
        assert_ne!(a.doc.get_actor(), b.doc.get_actor());
        a.set("The quick brown fox jumped").unwrap();
        b.set("The very quick brown fox").unwrap();
        a.doc.merge(&mut b.doc).unwrap();
        assert_eq!(a.text().unwrap(), "The very quick brown fox jumped");
    }
}
