//! A board: a pan-and-zoom surface of HTML items, for a team and its agents
//! to make sense of material together, and for agents to draw mocks on.
//!
//! Items are notes, text, cards (a corpus item shown live), stamps, sections
//! and frames (an HTML document, such as a mock). The browser lays every item
//! out, so text always fits its box. Only widths are stored for most items;
//! heights come from the content. A writer that cannot measure text, such as
//! an agent or this server, places an item *relative to* another
//! ([`Anchor`]: below it, or to its right) and the browser resolves the
//! position after measuring. Items placed by hand have `x` and `y`.
//!
//! An item inside a section has the section as its `parent`, and its
//! coordinates are relative to the section, so moving a section moves what
//! is in it. A stamp's parent is the item it is stamped on.
//!
//! This crate holds the model and the rules: [`add`] and [`update`] turn a
//! request into [`Change`]s against the board's current items. Storage,
//! sign-in and the corpus belong to the host.

use std::collections::{HashMap, HashSet};

use anyhow::{Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};

/// Gap the browser leaves between an item and the item anchored to it.
pub const GAP: f64 = 24.0;
/// Gap between columns placed for items that name no position.
pub const COLUMN_GAP: f64 = 80.0;
/// Inset of the first item placed in a section.
pub const SECTION_INSET: f64 = 24.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Note,
    Text,
    Card,
    Stamp,
    Section,
    Frame,
}

impl Kind {
    pub fn default_width(self) -> f64 {
        match self {
            Kind::Note => 240.0,
            Kind::Text => 320.0,
            Kind::Card => 300.0,
            Kind::Stamp => 0.0,
            Kind::Section => 640.0,
            Kind::Frame => 1280.0,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Side {
    Below,
    Right,
}

/// Place this item below, or to the right of, another item with the same
/// parent. Several items anchored to the same side of one item stack in
/// `order`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Anchor {
    pub to: String,
    pub side: Side,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Item {
    pub id: String,
    pub kind: Kind,
    /// Paint order, and stacking order among items anchored to one side.
    pub order: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub anchor: Option<Anchor>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub x: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub y: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub w: Option<f64>,
    /// Frames have a height; a section's is its minimum.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub h: Option<f64>,
    /// Inline markdown: a note's or text's body, a section's or frame's title.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
    /// The corpus item a card shows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    /// A frame's HTML document.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub html: Option<String>,
    /// A stamp's emoji.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub emoji: Option<String>,
    /// Who placed a stamp.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
}

impl Item {
    fn new(id: String, kind: Kind, order: f64) -> Self {
        Item {
            id,
            kind,
            order,
            parent: None,
            anchor: None,
            x: None,
            y: None,
            w: None,
            h: None,
            text: None,
            color: None,
            target: None,
            html: None,
            emoji: None,
            author: None,
        }
    }

    pub fn width(&self) -> f64 {
        self.w.unwrap_or_else(|| self.kind.default_width())
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Change {
    Put(Box<Item>),
    Remove(String),
}

pub const NOTE_COLORS: &[&str] = &[
    "yellow", "orange", "red", "pink", "purple", "blue", "teal", "green", "gray", "white",
];

/// Device sizes a frame can name instead of `w` and `h`.
pub const DEVICES: &[(&str, f64, f64)] = &[
    ("phone", 390.0, 844.0),
    ("tablet", 834.0, 1194.0),
    ("desktop", 1280.0, 800.0),
];

fn valid_id(id: &str) -> bool {
    (3..=40).contains(&id.len())
        && id
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
}

struct Board {
    items: Vec<Item>,
    index: HashMap<String, usize>,
    order: f64,
}

impl Board {
    fn new(items: &[Item]) -> Self {
        let items = items.to_vec();
        let index = items
            .iter()
            .enumerate()
            .map(|(i, it)| (it.id.clone(), i))
            .collect();
        let order = items.iter().map(|i| i.order).fold(0.0, f64::max);
        Board {
            items,
            index,
            order,
        }
    }

    fn get(&self, id: &str) -> Option<&Item> {
        self.index.get(id).map(|i| &self.items[*i])
    }

    fn require(&self, id: &str) -> Result<&Item> {
        self.get(id)
            .ok_or_else(|| anyhow!("no item {id} on this board"))
    }

    fn put(&mut self, item: Item) {
        match self.index.get(&item.id) {
            Some(i) => self.items[*i] = item,
            None => {
                self.index.insert(item.id.clone(), self.items.len());
                self.items.push(item);
            }
        }
    }

    fn next_order(&mut self) -> f64 {
        self.order += 1.0;
        self.order
    }

    fn children<'a>(&'a self, parent: &'a str) -> impl Iterator<Item = &'a Item> + 'a {
        self.items
            .iter()
            .filter(move |i| i.parent.as_deref() == Some(parent))
    }

    /// The left edge of a top-level item, which is known without heights:
    /// an item below another shares its left edge; one to its right starts
    /// past its width.
    fn left(&self, item: &Item) -> f64 {
        let mut seen = HashSet::new();
        let mut it = item;
        let mut offset = 0.0;
        while let Some(a) = &it.anchor {
            if !seen.insert(it.id.clone()) {
                break;
            }
            let Some(to) = self.get(&a.to) else { break };
            if a.side == Side::Right {
                offset += to.width() + GAP;
            }
            it = to;
        }
        it.x.unwrap_or(0.0) + offset
    }

    /// Where a new column starts: right of everything at the top level.
    fn next_column(&self) -> f64 {
        self.items
            .iter()
            .filter(|i| i.parent.is_none() && i.kind != Kind::Stamp)
            .map(|i| self.left(i) + i.width() + COLUMN_GAP)
            .fold(0.0, f64::max)
    }

    /// Whether following anchors from `from` reaches `to`.
    fn anchored_through(&self, from: &str, to: &str) -> bool {
        let mut seen = HashSet::new();
        let mut at = from.to_string();
        while seen.insert(at.clone()) {
            if at == to {
                return true;
            }
            match self.get(&at).and_then(|i| i.anchor.as_ref()) {
                Some(a) => at = a.to.clone(),
                None => return false,
            }
        }
        false
    }

    /// Whether `id` is `ancestor` or inside it.
    fn within(&self, id: &str, ancestor: &str) -> bool {
        let mut at = Some(id.to_string());
        let mut seen = HashSet::new();
        while let Some(cur) = at {
            if cur == ancestor {
                return true;
            }
            if !seen.insert(cur.clone()) {
                return false;
            }
            at = self.get(&cur).and_then(|i| i.parent.clone());
        }
        false
    }
}

fn num(spec: &Json, key: &str) -> Result<Option<f64>> {
    match spec.get(key) {
        None | Some(Json::Null) => Ok(None),
        Some(v) => v
            .as_f64()
            .filter(|n| n.is_finite())
            .map(Some)
            .ok_or_else(|| anyhow!("{key} must be a number")),
    }
}

fn text(spec: &Json, key: &str) -> Option<String> {
    spec.get(key).and_then(Json::as_str).map(str::to_owned)
}

fn kind_of(spec: &Json) -> Result<Kind> {
    if let Some(k) = spec.get("kind").and_then(Json::as_str) {
        return serde_json::from_value(json!(k)).map_err(|_| {
            anyhow!("unknown kind {k}: use note, text, card, stamp, section or frame")
        });
    }
    Ok(if spec.get("stamp").is_some() {
        Kind::Stamp
    } else if spec.get("section").is_some() || spec.get("items").is_some() {
        Kind::Section
    } else if spec.get("html").is_some() {
        Kind::Frame
    } else if spec.get("target").is_some() {
        Kind::Card
    } else {
        Kind::Note
    })
}

struct Adding<'a, F: FnMut() -> String> {
    board: Board,
    changes: Vec<Change>,
    created: Vec<String>,
    /// The last item placed in each column this request started, by parent.
    last_default: HashMap<Option<String>, String>,
    author: Option<&'a str>,
    new_id: F,
}

impl<F: FnMut() -> String> Adding<'_, F> {
    fn add(&mut self, spec: &Json, parent: Option<String>) -> Result<String> {
        let kind = kind_of(spec)?;
        let id = match text(spec, "id") {
            Some(id) if !valid_id(&id) => {
                bail!("invalid id {id}: use 3-40 chars of a-z, 0-9, - or _")
            }
            Some(id) if self.board.get(&id).is_some() => bail!("{id} is already on this board"),
            Some(id) => id,
            None => (self.new_id)(),
        };
        let order = self.board.next_order();
        let mut item = Item::new(id.clone(), kind, order);
        item.w = num(spec, "w")?;
        item.h = num(spec, "h")?;
        item.color = text(spec, "color");
        if let Some(c) = &item.color
            && kind == Kind::Note
            && !NOTE_COLORS.contains(&c.as_str())
        {
            bail!(
                "unknown note color {c}; use one of {}",
                NOTE_COLORS.join(", ")
            );
        }
        match kind {
            Kind::Note | Kind::Text => {
                item.text = Some(text(spec, "text").ok_or_else(|| {
                    anyhow!(
                        "a {} needs text",
                        if kind == Kind::Note {
                            "note"
                        } else {
                            "text item"
                        }
                    )
                })?);
            }
            Kind::Card => {
                item.target =
                    Some(text(spec, "target").ok_or_else(|| anyhow!("a card needs a target id"))?);
            }
            Kind::Section => {
                item.text = text(spec, "section").or_else(|| text(spec, "text"));
            }
            Kind::Frame => {
                item.html = Some(text(spec, "html").ok_or_else(|| anyhow!("a frame needs html"))?);
                item.text = text(spec, "title").or_else(|| text(spec, "text"));
                if let Some(device) = text(spec, "device") {
                    let (_, w, h) = DEVICES
                        .iter()
                        .find(|(name, _, _)| *name == device)
                        .ok_or_else(|| {
                            anyhow!("unknown device {device}: use phone, tablet or desktop")
                        })?;
                    item.w = item.w.or(Some(*w));
                    item.h = item.h.or(Some(*h));
                }
                item.h = item.h.or(Some(800.0));
            }
            Kind::Stamp => {
                item.emoji = Some(
                    text(spec, "stamp")
                        .filter(|s| !s.is_empty())
                        .ok_or_else(|| anyhow!("a stamp needs an emoji in stamp"))?,
                );
                item.author = self.author.map(str::to_owned);
                let on = text(spec, "on")
                    .ok_or_else(|| anyhow!("a stamp needs on: the item it is stamped on"))?;
                if self.board.require(&on)?.kind == Kind::Stamp {
                    bail!("a stamp goes on an item, not on another stamp");
                }
                item.parent = Some(on);
                self.board.put(item.clone());
                self.changes.push(Change::Put(Box::new(item)));
                self.created.push(id.clone());
                return Ok(id);
            }
        }
        self.place(&mut item, spec, parent)?;
        self.board.put(item.clone());
        self.changes.push(Change::Put(Box::new(item.clone())));
        self.created.push(id.clone());
        if kind == Kind::Section
            && let Some(children) = spec.get("items")
        {
            let children = children
                .as_array()
                .ok_or_else(|| anyhow!("a section's items must be a list"))?;
            for child in children {
                self.add(child, Some(id.clone()))?;
            }
        }
        Ok(id)
    }

    fn place(&mut self, item: &mut Item, spec: &Json, parent: Option<String>) -> Result<()> {
        let inside = match text(spec, "inside") {
            Some(s) => {
                if self.board.require(&s)?.kind != Kind::Section {
                    bail!("{s} is not a section; only sections hold items");
                }
                Some(s)
            }
            None => parent,
        };
        let anchor = match (text(spec, "below"), text(spec, "right_of")) {
            (Some(_), Some(_)) => bail!("give below or right_of, not both"),
            (Some(to), None) => Some(Anchor {
                to,
                side: Side::Below,
            }),
            (None, Some(to)) => Some(Anchor {
                to,
                side: Side::Right,
            }),
            (None, None) => None,
        };
        let (x, y) = (num(spec, "x")?, num(spec, "y")?);
        if let Some(anchor) = anchor {
            if x.is_some() || y.is_some() {
                bail!("give x and y, or below / right_of, not both");
            }
            let to = self.board.require(&anchor.to)?;
            if to.kind == Kind::Stamp {
                bail!("items cannot be placed relative to a stamp");
            }
            // An item anchored to another sits beside it, so in its section.
            let parent = to.parent.clone();
            if inside.is_some() && inside != parent {
                bail!(
                    "{} is not in section {}",
                    anchor.to,
                    inside.unwrap_or_default()
                );
            }
            item.parent = parent;
            item.anchor = Some(anchor);
            return Ok(());
        }
        item.parent = inside.clone();
        match (x, y) {
            (Some(x), Some(y)) => {
                item.x = Some(x);
                item.y = Some(y);
            }
            (None, None) => {
                // Below the last item this request placed here, else at the
                // start of a fresh column or below a section's last item.
                if let Some(prev) = self.last_default.get(&inside) {
                    item.anchor = Some(Anchor {
                        to: prev.clone(),
                        side: Side::Below,
                    });
                } else if let Some(section) = &inside {
                    let last = self
                        .board
                        .children(section)
                        .filter(|i| i.kind != Kind::Stamp)
                        .max_by(|a, b| a.order.total_cmp(&b.order));
                    match last {
                        Some(last) => {
                            item.anchor = Some(Anchor {
                                to: last.id.clone(),
                                side: Side::Below,
                            });
                        }
                        None => {
                            item.x = Some(SECTION_INSET);
                            item.y = Some(SECTION_INSET);
                        }
                    }
                } else {
                    item.x = Some(self.board.next_column());
                    item.y = Some(0.0);
                }
                self.last_default.insert(inside, item.id.clone());
            }
            _ => bail!("give both x and y"),
        }
        Ok(())
    }
}

/// Add the items `request` describes (`{items: [...]}`) to a board holding
/// `items`. Returns the changes to store and the new items' ids, in order.
/// `author` is recorded on stamps; `new_id` makes ids for items without one.
pub fn add(
    items: &[Item],
    request: &Json,
    author: Option<&str>,
    new_id: impl FnMut() -> String,
) -> Result<(Vec<Change>, Vec<String>)> {
    let specs = request
        .get("items")
        .and_then(Json::as_array)
        .filter(|a| !a.is_empty())
        .ok_or_else(|| anyhow!("items must be a non-empty list"))?;
    let mut adding = Adding {
        board: Board::new(items),
        changes: Vec::new(),
        created: Vec::new(),
        last_default: HashMap::new(),
        author,
        new_id,
    };
    for spec in specs {
        let parent = text(spec, "inside");
        adding.add(spec, parent)?;
    }
    Ok((adding.changes, adding.created))
}

/// Apply `request` (`{updates: [{id, ...}], remove: [ids]}`) to a board
/// holding `items`.
///
/// An update can set `text`, `color`, `w`, `h`, `html`, `x` and `y` (which
/// frees an anchored item), `anchor` (`{to, side}`, or null), `parent` (a
/// section, or null for the board; give `x` and `y` with it) and `front`
/// (paint above everything). Removing an item removes what is inside it and
/// the stamps on it; items anchored to it take its place.
pub fn update(items: &[Item], request: &Json) -> Result<Vec<Change>> {
    let mut board = Board::new(items);
    let mut touched: Vec<String> = Vec::new();
    for up in request
        .get("updates")
        .and_then(Json::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default()
    {
        let id = text(up, "id").ok_or_else(|| anyhow!("each update needs an id"))?;
        let mut item = board.require(&id)?.clone();
        for (key, field) in [
            ("text", &mut item.text),
            ("color", &mut item.color),
            ("html", &mut item.html),
        ] {
            match up.get(key) {
                Some(Json::String(s)) => *field = Some(s.clone()),
                Some(Json::Null) => *field = None,
                _ => {}
            }
        }
        if up.get("html").is_some() && item.kind != Kind::Frame {
            bail!("only a frame has html");
        }
        for (key, field) in [("w", &mut item.w), ("h", &mut item.h)] {
            if up.get(key).is_some() {
                *field = num(up, key)?;
            }
        }
        if let Some(parent) = up.get("parent") {
            let parent = parent.as_str().map(str::to_owned);
            if item.kind == Kind::Stamp {
                bail!("a stamp stays on its item");
            }
            if let Some(p) = &parent {
                if board.require(p)?.kind != Kind::Section {
                    bail!("{p} is not a section");
                }
                if board.within(p, &id) {
                    bail!("a section cannot go inside itself");
                }
            }
            if parent != item.parent {
                if up.get("x").is_none() || up.get("y").is_none() {
                    bail!("give x and y, in the new parent's coordinates, when moving {id}");
                }
                item.parent = parent;
                item.anchor = None;
            }
        }
        match (num(up, "x")?, num(up, "y")?) {
            (Some(x), Some(y)) => {
                item.x = Some(x);
                item.y = Some(y);
                item.anchor = None;
            }
            (None, None) => {}
            _ => bail!("give both x and y"),
        }
        if let Some(anchor) = up.get("anchor") {
            if anchor.is_null() {
                if item.anchor.is_some() && item.x.is_none() {
                    bail!("give x and y to free {id} from its anchor");
                }
                item.anchor = None;
            } else {
                let anchor: Anchor = serde_json::from_value(anchor.clone())
                    .map_err(|_| anyhow!("anchor is {{to, side: below|right}}"))?;
                let to = board.require(&anchor.to)?;
                if to.parent != item.parent || to.kind == Kind::Stamp {
                    bail!("{id} can only be placed relative to an item beside it");
                }
                if board.anchored_through(&anchor.to, &id) {
                    bail!("{} is already placed relative to {id}", anchor.to);
                }
                item.anchor = Some(anchor);
            }
        }
        if up.get("front").and_then(Json::as_bool) == Some(true) {
            item.order = board.next_order();
        }
        if !touched.contains(&id) {
            touched.push(id.clone());
        }
        board.put(item);
    }

    let mut removed: Vec<String> = Vec::new();
    for id in request
        .get("remove")
        .and_then(Json::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default()
    {
        let id = id.as_str().ok_or_else(|| anyhow!("remove takes ids"))?;
        board.require(id)?;
        // The item, what is inside it, and the stamps on all of those.
        let mut queue = vec![id.to_string()];
        while let Some(cur) = queue.pop() {
            if removed.contains(&cur) {
                continue;
            }
            queue.extend(board.children(&cur).map(|c| c.id.clone()));
            removed.push(cur);
        }
    }
    // Items anchored to a removed item take its place.
    let gone: HashSet<&String> = removed.iter().collect();
    let ids: Vec<String> = board.items.iter().map(|i| i.id.clone()).collect();
    for id in ids {
        if gone.contains(&id) {
            continue;
        }
        let mut item = board.get(&id).unwrap().clone();
        let mut changed = false;
        while let Some(a) = item.anchor.clone().filter(|a| gone.contains(&a.to)) {
            let to = board.get(&a.to).unwrap();
            item.anchor = to.anchor.clone();
            if item.anchor.is_none() {
                item.x = to.x;
                item.y = to.y;
            }
            changed = true;
        }
        if changed {
            if !touched.contains(&id) {
                touched.push(id.clone());
            }
            board.put(item);
        }
    }
    let mut changes: Vec<Change> = touched
        .iter()
        .filter(|id| !gone.contains(id))
        .map(|id| Change::Put(Box::new(board.get(id).unwrap().clone())))
        .collect();
    changes.extend(removed.into_iter().map(Change::Remove));
    Ok(changes)
}

/// The board's commands, for a host's catalog: name, description and the
/// JSON schema of the arguments besides the board's id.
pub fn commands() -> Vec<(&'static str, &'static str, Json)> {
    let place = json!({
        "below": { "type": "string", "description": "Put it under this item (same section); the browser measures, so nothing overlaps. Several items below one item stack." },
        "right_of": { "type": "string", "description": "Put it to the right of this item." },
        "inside": { "type": "string", "description": "A section to put it in." },
        "x": { "type": "number" }, "y": { "type": "number" }
    });
    let mut item = json!({
        "type": "object",
        "properties": {
            "id": { "type": "string", "description": "Optional id (a-z, 0-9, -, _), so later items in the same call can be placed relative to it." },
            "kind": { "type": "string", "enum": ["note", "text", "card", "stamp", "section", "frame"], "description": "Usually inferred: stamp, section/items, html, target, else note." },
            "text": { "type": "string", "description": "Note: one thought, usually one or two short sentences. Notes and text support inline markdown. Section or frame: its title." },
            "color": { "type": "string", "enum": NOTE_COLORS },
            "target": { "type": "string", "description": "Card: the page, row, database or block it shows, live." },
            "html": { "type": "string", "description": "Frame: a complete HTML document, e.g. a high-fidelity mock. It renders sandboxed: no scripts run, no network." },
            "device": { "type": "string", "enum": ["phone", "tablet", "desktop"], "description": "Frame size." },
            "section": { "type": "string", "description": "Make a section with this title." },
            "items": { "type": "array", "items": { "type": "object" }, "description": "A section's contents, placed in it in order." },
            "stamp": { "type": "string", "description": "An emoji to stamp on the item named by on." },
            "on": { "type": "string" },
            "w": { "type": "number" }, "h": { "type": "number", "description": "Frames and sections only; other heights fit their content." }
        }
    });
    item["properties"]
        .as_object_mut()
        .unwrap()
        .extend(place.as_object().unwrap().clone());
    vec![
        (
            "get_board",
            "Read a board: every item with its kind, text, target, parent section and placement.",
            json!({ "type": "object", "properties": {} }),
        ),
        (
            "add_to_board",
            concat!(
                "Put notes, text, live corpus cards, stamps, sections and HTML frames on a board. ",
                "For questions about an interface, answer on the canvas with a drawing. Use an HTML frame with a small mock for layout, two labeled states and an arrow for navigation, or a key-to-destination diagram for focus. ",
                "Give each drawing a short visible question title and a one-line conclusion. An answer must identify its question even with its neighbors hidden: placement anchors have no visible connector. ",
                "Read the existing board first and preserve its contents and positions. Place each answer beside its question when space allows. Reserve plain stickies for answers where text alone is clearest. Link detailed evidence. ",
                "Relative placement inherits the target's section. Use inside for a section. With no placement, the first item starts a new column and later items stack below it.",
            ),
            json!({ "type": "object", "properties": { "items": { "type": "array", "minItems": 1, "items": item } }, "required": ["items"] }),
        ),
        (
            "update_board",
            "Change, move or remove items on a board. Removing a section removes what is in it; items placed below or beside a removed item take its place.",
            json!({ "type": "object", "properties": {
                "updates": { "type": "array", "items": { "type": "object", "properties": {
                    "id": { "type": "string" }, "text": { "type": ["string", "null"] }, "color": { "type": ["string", "null"] },
                    "html": { "type": "string" }, "w": { "type": "number" }, "h": { "type": "number" },
                    "x": { "type": "number" }, "y": { "type": "number" },
                    "anchor": { "type": ["object", "null"], "description": "{to, side: below|right}" },
                    "parent": { "type": ["string", "null"], "description": "Section to move into, or null for the board; give x and y with it." },
                    "front": { "type": "boolean" }
                }, "required": ["id"] } },
                "remove": { "type": "array", "items": { "type": "string" } }
            } }),
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ids() -> impl FnMut() -> String {
        let mut n = 0;
        move || {
            n += 1;
            format!("item-{n}")
        }
    }

    fn apply(items: &mut Vec<Item>, changes: Vec<Change>) {
        for c in changes {
            match c {
                Change::Put(item) => match items.iter_mut().find(|i| i.id == item.id) {
                    Some(slot) => *slot = *item,
                    None => items.push(*item),
                },
                Change::Remove(id) => items.retain(|i| i.id != id),
            }
        }
    }

    fn board(request: Json) -> Vec<Item> {
        let mut items = Vec::new();
        let (changes, _) = add(&items, &request, Some("jack"), ids()).unwrap();
        apply(&mut items, changes);
        items
    }

    fn get<'a>(items: &'a [Item], id: &str) -> &'a Item {
        items.iter().find(|i| i.id == id).unwrap()
    }

    #[test]
    fn it_stacks_unplaced_items_in_a_new_column_right_of_the_board() {
        let mut items =
            board(json!({"items": [{"id": "a1x", "text": "first", "x": 0, "y": 0, "w": 200}]}));
        let (changes, created) = add(
            &items,
            &json!({"items": [{"text": "one"}, {"target": "page-1"}]}),
            None,
            ids(),
        )
        .unwrap();
        apply(&mut items, changes);
        let first = get(&items, &created[0]);
        assert_eq!((first.x, first.y), (Some(200.0 + COLUMN_GAP), Some(0.0)));
        let second = get(&items, &created[1]);
        assert_eq!(second.kind, Kind::Card);
        assert_eq!(
            second.anchor,
            Some(Anchor {
                to: created[0].clone(),
                side: Side::Below
            })
        );
        assert_eq!(
            second.x, None,
            "the browser places it, after measuring the note"
        );
    }

    #[test]
    fn it_places_a_section_s_items_inside_it_one_below_another() {
        let items = board(json!({"items": [
            {"id": "sec", "section": "Open", "items": [{"id": "c1x", "target": "bug-1"}, {"id": "c2x", "target": "bug-2"}]}
        ]}));
        let (c1, c2) = (get(&items, "c1x"), get(&items, "c2x"));
        assert_eq!(c1.parent.as_deref(), Some("sec"));
        assert_eq!((c1.x, c1.y), (Some(SECTION_INSET), Some(SECTION_INSET)));
        assert_eq!(
            c2.anchor,
            Some(Anchor {
                to: "c1x".into(),
                side: Side::Below
            })
        );
        assert_eq!(c2.parent.as_deref(), Some("sec"));
    }

    #[test]
    fn it_puts_an_item_anchored_to_a_sectioned_item_in_that_section() {
        let mut items = board(
            json!({"items": [{"id": "sec", "section": "Open", "items": [{"id": "c1x", "target": "bug-1"}]}]}),
        );
        let (changes, created) = add(
            &items,
            &json!({"items": [{"text": "why", "right_of": "c1x"}]}),
            None,
            ids(),
        )
        .unwrap();
        apply(&mut items, changes);
        assert_eq!(get(&items, &created[0]).parent.as_deref(), Some("sec"));
        let err = add(
            &items,
            &json!({"items": [{"text": "x", "below": "c1x", "inside": "other"}]}),
            None,
            ids(),
        );
        assert!(err.is_err());
    }

    #[test]
    fn it_stamps_an_item_as_its_author_and_removes_stamps_with_it() {
        let mut items =
            board(json!({"items": [{"id": "n1x", "text": "idea"}, {"stamp": "👍", "on": "n1x"}]}));
        let stamp = items
            .iter()
            .find(|i| i.kind == Kind::Stamp)
            .unwrap()
            .clone();
        assert_eq!(stamp.parent.as_deref(), Some("n1x"));
        assert_eq!(stamp.author.as_deref(), Some("jack"));
        let changes = update(&items, &json!({"remove": ["n1x"]})).unwrap();
        apply(&mut items, changes);
        assert!(items.is_empty());
    }

    #[test]
    fn it_moves_items_below_a_removed_item_into_its_place() {
        let mut items = board(json!({"items": [
            {"id": "top", "text": "a", "x": 10, "y": 20},
            {"id": "mid", "text": "b", "below": "top"},
            {"id": "low", "text": "c", "below": "mid"}
        ]}));
        let changes = update(&items, &json!({"remove": ["mid"]})).unwrap();
        apply(&mut items, changes);
        assert_eq!(
            get(&items, "low").anchor,
            Some(Anchor {
                to: "top".into(),
                side: Side::Below
            })
        );
        let changes = update(&items, &json!({"remove": ["top"]})).unwrap();
        apply(&mut items, changes);
        let low = get(&items, "low");
        assert_eq!(
            (low.anchor.clone(), low.x, low.y),
            (None, Some(10.0), Some(20.0))
        );
    }

    #[test]
    fn it_removes_a_section_with_everything_in_it() {
        let mut items = board(json!({"items": [
            {"id": "sec", "section": "S", "items": [{"id": "in1", "text": "a"}]},
            {"stamp": "⭐", "on": "in1"},
            {"id": "out", "text": "b", "x": 900, "y": 0}
        ]}));
        let changes = update(&items, &json!({"remove": ["sec"]})).unwrap();
        apply(&mut items, changes);
        assert_eq!(
            items.iter().map(|i| i.id.as_str()).collect::<Vec<_>>(),
            ["out"]
        );
    }

    #[test]
    fn it_needs_coordinates_to_move_an_item_into_a_section() {
        let mut items = board(json!({"items": [
            {"id": "sec", "section": "S", "x": 0, "y": 0},
            {"id": "n1x", "text": "a", "below": "sec"}
        ]}));
        assert!(
            update(
                &items,
                &json!({"updates": [{"id": "n1x", "parent": "sec"}]})
            )
            .is_err()
        );
        let changes = update(
            &items,
            &json!({"updates": [{"id": "n1x", "parent": "sec", "x": 30, "y": 40}]}),
        )
        .unwrap();
        apply(&mut items, changes);
        let n = get(&items, "n1x");
        assert_eq!(
            (n.parent.as_deref(), n.anchor.clone(), n.x),
            (Some("sec"), None, Some(30.0))
        );
        assert!(
            update(
                &items,
                &json!({"updates": [{"id": "sec", "parent": "sec", "x": 0, "y": 0}]})
            )
            .is_err()
        );
    }

    #[test]
    fn it_refuses_an_anchor_that_would_loop() {
        let items = board(json!({"items": [
            {"id": "aaa", "text": "a", "x": 0, "y": 0},
            {"id": "bbb", "text": "b", "below": "aaa"}
        ]}));
        let err = update(
            &items,
            &json!({"updates": [{"id": "aaa", "anchor": {"to": "bbb", "side": "below"}}]}),
        );
        assert!(
            err.unwrap_err()
                .to_string()
                .contains("already placed relative")
        );
    }

    #[test]
    fn it_sizes_a_frame_by_device() {
        let items = board(
            json!({"items": [{"id": "mock", "html": "<h1>Hi</h1>", "device": "phone", "title": "Fix plan"}]}),
        );
        let f = get(&items, "mock");
        assert_eq!((f.kind, f.w, f.h), (Kind::Frame, Some(390.0), Some(844.0)));
        assert_eq!(f.text.as_deref(), Some("Fix plan"));
    }

    #[test]
    fn it_explains_what_an_item_is_missing() {
        let err = |spec: Json| {
            add(&[], &json!({"items": [spec]}), None, ids())
                .unwrap_err()
                .to_string()
        };
        assert!(err(json!({})).contains("needs text"));
        assert!(err(json!({"stamp": "👍"})).contains("needs on"));
        assert!(err(json!({"text": "a", "color": "mauve"})).contains("unknown note color"));
        assert!(err(json!({"text": "a", "below": "nope"})).contains("no item nope"));
    }
}
