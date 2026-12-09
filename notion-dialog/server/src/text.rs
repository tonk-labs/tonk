//! How a block's text is kept, chosen by `NOTION_TEXT_STORE`.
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
use automerge::transaction::Transactable as _;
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
/// An Automerge change's bytes, many-valued on its block (`am-changes` with
/// `NOTION_TEXT_CHANGES=block`).
pub const CHANGE: &str = "notion.text/change";

/// Where an `am-changes` store keeps each change (`NOTION_TEXT_CHANGES`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Changes {
    /// An entity per change, named by its hash.
    Entity,
    /// An entity per change, named after its block so it sorts beside it.
    Prefixed,
    /// A value of the block's many-valued `CHANGE`.
    Block,
}

/// How documents are laid out in dialog.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Layout {
    /// Whether each save stores the document's heads (`NOTION_TEXT_HEADS`,
    /// on unless `0`); without them a read opens the document to learn them.
    pub heads: bool,
    pub changes: Changes,
}

impl Layout {
    pub fn from_env() -> Self {
        Layout {
            heads: std::env::var("NOTION_TEXT_HEADS").as_deref() != Ok("0"),
            changes: match std::env::var("NOTION_TEXT_CHANGES").as_deref() {
                Ok("prefixed") => Changes::Prefixed,
                Ok("block") => Changes::Block,
                _ => Changes::Entity,
            },
        }
    }
}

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
            Ok("rebase") => Mode::Rebase,
            Ok("am-changes") => Mode::AmChanges,
            Ok("am-doc") => Mode::AmDoc,
            _ => Mode::Plain,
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
    /// A new document holding `text`.
    pub fn new(text: &str) -> Result<Self> {
        let mut doc = AutoCommit::new();
        let obj = doc.put_object(ROOT, "text", ObjType::Text)?;
        doc.update_text(&obj, text)?;
        doc.commit();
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
    /// document does not hold are refused.
    pub fn merge_at(&mut self, base: &[ChangeHash], text: &str) -> Result<Vec<ChangeHash>> {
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

    /// The changes made since the last commit to dialog.
    pub fn unpersisted(&mut self) -> Vec<AmChange> {
        let persisted = self.persisted.clone();
        self.doc.get_changes(&persisted)
    }

    /// Whether dialog holds any of the document.
    pub fn stored(&self) -> bool {
        !self.persisted.is_empty()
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
    let mut doc = Doc::new(base)?;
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
}

pub fn bytes(value: Option<&Value>) -> Option<&[u8]> {
    match value {
        Some(Value::Bytes(b)) => Some(b),
        _ => None,
    }
}
