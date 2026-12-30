//! Which entity each row of a drawing is of, for the page to say it where a
//! person points.

use std::collections::BTreeMap;
use std::sync::Arc;

use dialog_corpus::{Entity, Value};
use dialog_html::wire::WireOp;
use dialog_notation::Syntax;
use dialog_notation::view::mount::{Edit, Path};
use dialog_notation::view::shape::{Part, Shaped};
use serde::Serialize;

/// A row, by the node that stands for it: everything else it draws is under
/// that one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Row {
    /// The node, by its id in the operations.
    pub node: u32,
    /// The entity it is of.
    pub entity: String,
    /// The relation it was read by, `app.todo/title`.
    pub relation: String,
}

/// The variables a row can be of, each with the relation read of it.
type Read = Vec<(String, Arc<str>)>;

/// The rows of one drawing.
pub(crate) struct Rows {
    /// What a row is of, by its chain and level.
    read: Vec<Vec<Read>>,
    /// The rows that stand: the entity each is of, and the relation.
    held: BTreeMap<u32, (Entity, Arc<str>)>,
}

/// The relation `premise` reads and what it reads it of.
fn read(premise: &Syntax) -> Option<(&Syntax, String)> {
    let Syntax::Application(domain, read) = premise else {
        return None;
    };
    let Syntax::Reference(domain) = &**domain else {
        return None;
    };
    let name = read.terms.keys().find(|name| *name != "of")?;
    Some((read.items.first()?, format!("{domain}/{name}")))
}

/// The variables that tell the rows of `part` apart, each with the relation
/// read of it; with the one that finds it, where none is.
fn of(part: &Part) -> Read {
    let fields = part.identity.iter();
    let named = fields.filter_map(|field| {
        let variable = Syntax::Variable(field.clone());
        let premises = || part.premises.iter();
        let own = premises().filter_map(read).find(|(of, _)| **of == variable);
        let found = || {
            let held = |premise: &&Syntax| {
                let mut variables = Vec::new();
                premise.variables(&mut variables);
                variables.contains(field)
            };
            premises().filter(held).find_map(read)
        };
        let (_, relation) = own.or_else(found)?;
        Some((field.clone(), relation.into()))
    });
    named.collect()
}

impl Rows {
    /// Those of a drawing of `shaped`, none of them drawn yet. The view is of
    /// `model`, and so is its first row.
    pub(crate) fn new(shaped: &Shaped, model: &str) -> Rows {
        let model: Arc<str> = model.into();
        let part = |at: usize| match shaped.parts.get(at) {
            Some(part) if part.parent.is_none() => {
                let subject = part.identity.iter();
                subject.map(|of| (of.clone(), model.clone())).collect()
            }
            Some(part) => of(part),
            None => Vec::new(),
        };
        let lines = shaped.lines();
        let read = lines.iter().map(|line| {
            let levels = line.levels.iter();
            levels.map(|level| part(level.place)).collect()
        });
        Rows {
            read: read.collect(),
            held: BTreeMap::new(),
        }
    }

    /// Follow `edit`, which `ops` draw.
    pub(crate) fn follow(&mut self, edit: &Edit, ops: &[WireOp]) {
        let path = match edit {
            Edit::Insert { path, .. } | Edit::Move { to: path, .. } => path,
            Edit::Remove { .. } => {
                for op in ops {
                    if let WireOp::Remove { dropped, .. } = op {
                        self.held.retain(|node, _| !dropped.contains(node));
                    }
                }
                return;
            }
            Edit::Set { .. } => return,
        };
        // What is in a row is placed before it is.
        let placed = ops.iter().rev().find_map(|op| match op {
            WireOp::Place { id, .. } => Some(*id),
            _ => None,
        });
        if let (Some(node), Some(row)) = (placed, self.row(path)) {
            self.held.insert(node, row);
        }
    }

    fn row(&self, path: &Path) -> Option<(Entity, Arc<str>)> {
        let step = path.last()?;
        let level = path.len() - 1;
        let mut fields = self.read.get(step.chain)?.get(level)?.iter();
        fields.find_map(|(field, relation)| {
            let mut key = step.key.values().iter();
            match key.find(|(name, _)| name == field)? {
                (_, Some(Value::Entity(of))) => Some((of.clone(), relation.clone())),
                _ => None,
            }
        })
    }

    /// Those that stand, in the order they were drawn.
    pub(crate) fn all(&self) -> Vec<Row> {
        let held = self.held.iter();
        let row = |(node, (entity, relation)): (&u32, &(Entity, Arc<str>))| Row {
            node: *node,
            entity: entity.to_string(),
            relation: relation.to_string(),
        };
        held.map(row).collect()
    }
}
