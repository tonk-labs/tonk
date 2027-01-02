//! What the operations of a first frame leave: a tree, and its text.

use std::collections::BTreeMap;

use dialog_html::{HtmlHost as _, HtmlNode, StringHost};

use crate::{RenderError, WireOp};

/// The nodes a view is drawn as.
#[derive(Debug, Default)]
pub struct Tree {
    nodes: BTreeMap<u32, Held>,
    roots: Vec<u32>,
}

#[derive(Debug)]
struct Held {
    node: HtmlNode,
    /// Whether it stands somewhere, under `parent` or at the root.
    placed: bool,
    parent: Option<u32>,
    children: Vec<u32>,
}

impl Tree {
    /// What `ops` leave, applied in order.
    pub fn of(ops: Vec<WireOp>) -> Result<Tree, RenderError> {
        let mut tree = Tree::default();
        for op in ops {
            match op {
                WireOp::Begin { .. } => tree = Tree::default(),
                WireOp::Create { id, node, .. } => {
                    let held = Held {
                        node,
                        placed: false,
                        parent: None,
                        children: Vec::new(),
                    };
                    tree.nodes.insert(id, held);
                }
                WireOp::Set { id, node } => tree.held(id)?.node = node,
                WireOp::Place { id, parent, before } => {
                    tree.take(id)?;
                    let held = tree.held(id)?;
                    (held.placed, held.parent) = (true, parent);
                    let beside = tree.beside(parent)?;
                    let at = match before {
                        Some(before) => beside
                            .iter()
                            .rposition(|held| *held == before)
                            .ok_or_else(|| unknown(before))?,
                        None => beside.len(),
                    };
                    beside.insert(at, id);
                }
                WireOp::Remove { id, dropped } => {
                    tree.take(id)?;
                    for id in dropped {
                        tree.nodes.remove(&id);
                    }
                }
            }
        }
        Ok(tree)
    }

    fn held(&mut self, id: u32) -> Result<&mut Held, RenderError> {
        self.nodes.get_mut(&id).ok_or_else(|| unknown(id))
    }

    fn beside(&mut self, parent: Option<u32>) -> Result<&mut Vec<u32>, RenderError> {
        match parent {
            Some(parent) => Ok(&mut self.held(parent)?.children),
            None => Ok(&mut self.roots),
        }
    }

    fn take(&mut self, id: u32) -> Result<(), RenderError> {
        let held = self.held(id)?;
        if std::mem::take(&mut held.placed) {
            let parent = held.parent.take();
            self.beside(parent)?.retain(|held| *held != id);
        }
        Ok(())
    }

    /// The nodes at its root, in order.
    pub fn roots(&self) -> &[u32] {
        &self.roots
    }

    /// The node `id`, and those under it, in order.
    pub fn node(&self, id: u32) -> Result<(&HtmlNode, &[u32]), RenderError> {
        let held = self.nodes.get(&id).ok_or_else(|| unknown(id))?;
        Ok((&held.node, &held.children))
    }
}

fn unknown(id: u32) -> RenderError {
    RenderError::Read(format!("a view is drawn with no node {id}"))
}

/// What is written before what `node` holds, and after it. Dialog's own
/// writer says it, so what is escaped and which element has no end tag is
/// said there alone.
pub fn tags(node: &HtmlNode) -> Result<(String, String), RenderError> {
    let mut host = StringHost::default();
    let failed = |error: dialog_html::HtmlError| RenderError::Read(error.to_string());
    let held = host.create(node.clone()).map_err(failed)?;
    host.place(&held, None, None).map_err(failed)?;
    let mut open = host.html();
    let mut close = String::new();
    if let HtmlNode::Element { tag, .. } = node {
        let end = format!("</{tag}>");
        if let Some(at) = open.strip_suffix(&end).map(str::len) {
            close = open.split_off(at);
        }
    }
    Ok((open, close))
}

/// The value `node` has of the attribute `name`, where it is not empty.
pub fn attribute<'a>(node: &'a HtmlNode, name: &str) -> Option<&'a str> {
    let HtmlNode::Element { attributes, .. } = node else {
        return None;
    };
    let found = attributes.iter().find(|(held, _)| held == name)?;
    found.1.as_deref().filter(|value| !value.is_empty())
}
