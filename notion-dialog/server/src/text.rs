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
            self.set(text)?;
            return Ok(self.doc.get_heads());
        }
        let mut fork = self.doc.fork_at(base)?;
        fork.set_actor(ActorId::random());
        if fork.text(&self.text)? != text {
            fork.update_text(&self.text, text)?;
            fork.commit();
            self.doc.merge(&mut fork)?;
        }
        Ok(fork.get_heads())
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
