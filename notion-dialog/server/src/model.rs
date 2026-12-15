//! Pages, blocks, databases, properties, views and comments, read from
//! and planned against dialog.
//!
//! Reads go to the store. A mutation is *planned*: it reads what it needs
//! and returns the changes to commit, so several plans can land as one
//! dialog commit (`batch`) and every commit can be undone.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::time::Instant;

use anyhow::{Result, anyhow, bail};
use dialog_corpus::Value;
use futures_util::future::BoxFuture;
use serde_json::{Map, Value as Json, json};
use tokio::sync::{Mutex, broadcast};

mod board;
mod handoff;
mod history;
pub mod members;
mod passage_search;
mod succession;

use crate::order;
use crate::schema::*;
use crate::store::{Attrs, Change, Store, entity};

tokio::task_local! {
    /// Who is running the current command, for change events.
    pub static ORIGIN: String;
}

pub fn now_ms() -> i128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i128)
        .unwrap_or(0)
}

pub fn new_id() -> String {
    const ALPHA: &[u8] = b"abcdefghijklmnopqrstuvwxyz";
    const ALNUM: &[u8] = b"abcdefghijklmnopqrstuvwxyz0123456789";
    let mut id = String::with_capacity(12);
    id.push(ALPHA[rand::random_range(0..ALPHA.len())] as char);
    for _ in 0..11 {
        id.push(ALNUM[rand::random_range(0..ALNUM.len())] as char);
    }
    id
}

fn semantic_scores(query: String, texts: Vec<String>) -> Result<Vec<f64>> {
    use std::process::{Command, Stdio};
    if std::env::var_os("NOTION_MINILM_DIR").is_none() {
        bail!("Semantic matching requires NOTION_MINILM_DIR");
    }
    let mut child = Command::new("python3")
        .arg(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../experiments/semantic_scores.py"
        ))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    let count = texts.len();
    let sent = serde_json::to_writer(child.stdin.take().unwrap(), &(query, texts));
    let output = child.wait_with_output()?;
    sent?;
    if !output.status.success() {
        bail!("Local embedding model failed");
    }
    let scores: Vec<f64> = serde_json::from_slice(&output.stdout)?;
    if scores.len() != count {
        bail!("Local model returned an unexpected number of scores");
    }
    Ok(scores)
}

pub fn valid_id(id: &str) -> bool {
    (3..=40).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
}

pub fn to_json(value: &Value) -> Json {
    match value {
        Value::String(s) => json!(s),
        Value::Float(f) => json!(f),
        Value::Boolean(b) => json!(b),
        Value::SignedInt(i) => json!(*i as i64),
        Value::UnsignedInt(u) => json!(*u as u64),
        Value::Entity(e) => json!(crate::store::id_of(e)),
        Value::Symbol(r) => json!(r.to_string()),
        Value::Bytes(_) | Value::Record(_) => Json::Null,
    }
}

/// Agents read row values by property name, the way they write them; the
/// interface keys them by property id. Rewrites `values` and `rows[].values`
/// of a result that lists its `properties`. A name two properties share keeps
/// the id, so no value is lost.
pub(crate) fn name_values(result: &mut Json) {
    let Some(props) = result.get("properties").and_then(Json::as_array) else {
        return;
    };
    let mut counts = std::collections::HashMap::<&str, usize>::new();
    for p in props {
        if let Some(name) = p.get("name").and_then(Json::as_str) {
            *counts.entry(name).or_default() += 1;
        }
    }
    let names: std::collections::HashMap<String, String> = props
        .iter()
        .filter_map(|p| {
            let id = p.get("id")?.as_str()?;
            let name = p.get("name")?.as_str()?;
            (counts[name] == 1).then(|| (id.to_string(), name.to_string()))
        })
        .collect();
    let rename = |values: &mut Json| {
        if let Some(map) = values.as_object_mut() {
            *map = std::mem::take(map)
                .into_iter()
                .map(|(k, v)| (names.get(&k).cloned().unwrap_or(k), v))
                .collect();
        }
    };
    if let Some(values) = result.get_mut("values") {
        rename(values);
    }
    if let Some(rows) = result.get_mut("rows").and_then(Json::as_array_mut) {
        for row in rows {
            if let Some(values) = row.get_mut("values") {
                rename(values);
            }
        }
    }
}

fn s(attrs: &Attrs, key: &str) -> Option<String> {
    match attrs.get(key) {
        Some(Value::String(s)) => Some(s.clone()),
        _ => None,
    }
}

fn b(attrs: &Attrs, key: &str) -> bool {
    matches!(attrs.get(key), Some(Value::Boolean(true)))
}

fn int(attrs: &Attrs, key: &str) -> Option<i64> {
    match attrs.get(key) {
        Some(Value::SignedInt(i)) => Some(*i as i64),
        Some(Value::UnsignedInt(u)) => Some(*u as i64),
        Some(Value::Float(f)) => Some(*f as i64),
        _ => None,
    }
}

fn parent_of(attrs: &Attrs) -> Option<String> {
    match attrs.get(PARENT) {
        Some(Value::Entity(e)) => Some(crate::store::id_of(e)),
        _ => None,
    }
}

fn eref(attrs: &Attrs, key: &str) -> Option<String> {
    match attrs.get(key) {
        Some(Value::Entity(e)) => Some(crate::store::id_of(e)),
        _ => None,
    }
}

/// Plain text of inline markdown, for search and titles.
pub fn plain(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '*' | '~' | '`' | '=' => {}
            '<' => {
                // Skip inline tags such as <u> and <span ...>.
                let mut tag = String::new();
                for t in chars.by_ref() {
                    if t == '>' {
                        break;
                    }
                    tag.push(t);
                }
            }
            '[' => {
                let mut label = String::new();
                for t in chars.by_ref() {
                    if t == ']' {
                        break;
                    }
                    label.push(t);
                }
                if chars.peek() == Some(&'(') {
                    for t in chars.by_ref() {
                        if t == ')' {
                            break;
                        }
                    }
                }
                out.push_str(&plain(&label));
            }
            '\\' => {
                if let Some(n) = chars.next() {
                    out.push(n);
                }
            }
            _ => out.push(c),
        }
    }
    out
}

/// A block as written by a caller: what `insert_blocks` takes.
#[derive(Debug, Clone, Default)]
pub struct BlockSpec {
    pub id: Option<String>,
    pub kind: String,
    pub text: Option<String>,
    pub checked: Option<bool>,
    pub language: Option<String>,
    pub icon: Option<String>,
    pub url: Option<String>,
    pub color: Option<String>,
    pub caption: Option<String>,
    pub children: Vec<BlockSpec>,
}

impl BlockSpec {
    pub fn from_json(value: &Json) -> Result<Self> {
        let kind = value
            .get("type")
            .and_then(Json::as_str)
            .unwrap_or("paragraph")
            .to_string();
        if !BLOCK_TYPES.contains(&kind.as_str()) || kind == "database" {
            bail!(
                "unknown block type {kind}; use one of {}",
                BLOCK_TYPES.join(", ")
            );
        }
        let get = |k: &str| value.get(k).and_then(Json::as_str).map(str::to_owned);
        let children = match value.get("children") {
            Some(Json::Array(items)) => items
                .iter()
                .map(BlockSpec::from_json)
                .collect::<Result<_>>()?,
            _ => Vec::new(),
        };
        let id = get("id");
        if let Some(id) = &id
            && !valid_id(id)
        {
            bail!("invalid id {id}: use 3-40 chars of a-z, 0-9, - or _");
        }
        let cells = value.get("cells").and_then(Json::as_array).map(|cells| {
            let cells: Vec<String> = cells
                .iter()
                .map(|c| c.as_str().map_or_else(|| c.to_string(), str::to_owned))
                .collect();
            crate::markdown::table_row(&cells)
        });
        Ok(Self {
            id,
            kind,
            text: cells.or_else(|| get("text")).or_else(|| get("title")),
            checked: value.get("checked").and_then(Json::as_bool),
            language: get("language"),
            icon: get("icon"),
            url: get("url"),
            color: get("color"),
            caption: get("caption"),
            children,
        })
    }
}

struct UndoEntry {
    key: Option<String>,
    at: Instant,
    forward: Vec<Change>,
    inverse: Vec<Change>,
    /// The text edits the step made, in order; undoing or redoing it
    /// reverses them, so others' typing since is kept.
    steps: Vec<crate::text::Step>,
}

/// One member's undo and redo steps.
type UndoStacks = (Vec<UndoEntry>, Vec<UndoEntry>);

/// The member running the current request (empty outside any).
/// `changes` with each "edited" time set to now: undoing or redoing is an
/// edit made now, and putting the old times back would make a page look
/// older than it is and list its versions out of order.
fn restamped(changes: &[Change]) -> Vec<Change> {
    let now = now_ms();
    changes
        .iter()
        .map(|c| match c {
            Change::Set(e, a, _) if a == EDITED => {
                Change::Set(e.clone(), a.clone(), Value::SignedInt(now))
            }
            c => c.clone(),
        })
        .collect()
}

fn author() -> String {
    crate::store::AUTHOR
        .try_with(Clone::clone)
        .unwrap_or_default()
}

pub struct App {
    pub store: Store,
    pub command_gate: tokio::sync::RwLock<()>,
    pub events: broadcast::Sender<String>,
    /// Undo and redo stacks per member: undo takes back your own last
    /// change, never someone else's.
    history: Mutex<HashMap<String, UndoStacks>>,
}

/// What a planned mutation commits, and what it answers.
pub struct Plan {
    pub changes: Vec<Change>,
    pub result: Json,
    /// Consecutive commits with the same key within a few seconds undo as
    /// one step (typing into one block).
    pub coalesce: Option<String>,
}

impl Plan {
    pub fn new(changes: Vec<Change>, result: Json) -> Self {
        Self {
            changes,
            result,
            coalesce: None,
        }
    }
}

fn set(id: &str, attr: &str, value: Value) -> Result<Change> {
    Ok(Change::Set(entity(id)?, attr.to_string(), value))
}

fn unset(id: &str, attr: &str) -> Result<Change> {
    Ok(Change::Unset(entity(id)?, attr.to_string()))
}

fn str_or_unset(id: &str, attr: &str, value: &str) -> Result<Change> {
    if value.is_empty() {
        unset(id, attr)
    } else {
        set(id, attr, Value::String(value.to_string()))
    }
}

impl App {
    pub fn new(store: Store) -> Self {
        let (events, _) = broadcast::channel(256);
        Self {
            store,
            command_gate: Default::default(),
            events,
            history: Mutex::new(HashMap::new()),
        }
    }

    // ---------------------------------------------------------------
    // Committing, undo and redo
    // ---------------------------------------------------------------

    async fn inverse_of(&self, changes: &[Change]) -> Result<Vec<Change>> {
        let mut seen: HashMap<String, Attrs> = HashMap::new();
        let mut inverse = Vec::new();
        let mut touched = HashSet::new();
        for change in changes {
            let (e, attr) = match change {
                Change::Set(e, a, _) | Change::Unset(e, a) => (e, a),
            };
            let key = format!("{e} {attr}");
            if !touched.insert(key) {
                continue;
            }
            let id = crate::store::id_of(e);
            if !seen.contains_key(&id) {
                seen.insert(id.clone(), self.store.attrs(&id).await?);
            }
            match seen[&id].get(attr) {
                Some(v) => inverse.push(Change::Set(e.clone(), attr.clone(), v.clone())),
                None => inverse.push(Change::Unset(e.clone(), attr.clone())),
            }
        }
        inverse.reverse();
        Ok(inverse)
    }

    /// Commit `changes` without recording them; answers the changes and
    /// their inverse.
    pub async fn commit_plan(&self, changes: Vec<Change>) -> Result<(Vec<Change>, Vec<Change>)> {
        if changes.is_empty() {
            return Ok((changes, Vec::new()));
        }
        let inverse = self.inverse_of(&changes).await?;
        self.store.commit(changes.clone()).await?;
        Ok((changes, inverse))
    }

    /// Record a committed change as one undo step.
    pub async fn record(
        &self,
        forward: Vec<Change>,
        inverse: Vec<Change>,
        steps: Vec<crate::text::Step>,
        coalesce: Option<String>,
    ) {
        if forward.is_empty() {
            return;
        }
        let mut history = self.history.lock().await;
        let (undo, redo) = history.entry(author()).or_default();
        redo.clear();
        let merge = match (undo.last(), &coalesce) {
            (Some(last), Some(key)) => {
                last.key.as_deref() == Some(key) && last.at.elapsed().as_secs() < 3
            }
            _ => false,
        };
        if merge {
            let last = undo.last_mut().expect("checked above");
            last.forward.extend(forward);
            last.steps.extend(steps);
            last.at = Instant::now();
        } else {
            undo.push(UndoEntry {
                key: coalesce,
                at: Instant::now(),
                forward,
                inverse,
                steps,
            });
            if undo.len() > 500 {
                undo.remove(0);
            }
        }
    }

    /// Commit `plan` to dialog, record it for undo, and tell listeners.
    pub async fn apply(&self, command: &str, plan: Plan) -> Result<Json> {
        if plan.changes.is_empty() {
            return Ok(plan.result);
        }
        let (forward, inverse) = self.commit_plan(plan.changes).await?;
        let steps = self.store.take_steps().await;
        self.notify_changes(command, &forward).await;
        self.record(forward, inverse, steps, plan.coalesce).await;
        Ok(plan.result)
    }

    pub async fn clear_history(&self) {
        self.history.lock().await.clear();
    }

    /// Tell listeners a command changed the workspace, and who ran it
    /// (a browser tab's client id, or `mcp`).
    pub fn notify(&self, command: &str) {
        self.send_event(json!({ "command": command }));
    }

    /// Tell listeners about committed `changes`, and what they reach, so a
    /// tab reloads only what they could have changed.
    async fn notify_changes(&self, command: &str, changes: &[Change]) {
        let mut event = json!({ "command": command });
        if let Some((pages, tree)) = self.reach(changes).await {
            event["pages"] = json!(pages);
            event["tree"] = json!(tree);
        }
        self.send_event(event);
    }

    fn send_event(&self, mut event: Json) {
        event["origin"] = json!(ORIGIN.try_with(Clone::clone).unwrap_or_default());
        let _ = self.events.send(event.to_string());
    }

    /// The pages `changes` show up on, and whether the sidebar could
    /// change. A block reaches its page; a page or a database also reaches
    /// the page or database holding it (its title shows there, its rows
    /// show in its database), and a database the page holding it; a page
    /// only stamped as edited reaches itself. `None`
    /// when a changed entity is not under any page, as when it was erased.
    async fn reach(&self, changes: &[Change]) -> Option<(BTreeSet<String>, bool)> {
        let mut pages = BTreeSet::new();
        let mut tree = false;
        // Each changed entity, and whether more than its edited time changed.
        let mut ids: BTreeMap<String, bool> = BTreeMap::new();
        for change in changes {
            let (Change::Set(e, attr, _) | Change::Unset(e, attr)) = change;
            *ids.entry(crate::store::id_of(e)).or_default() |= attr != EDITED;
            tree |= attr == TRASHED
                || attr == FAVORITE
                || attr.starts_with("notion.workspace/")
                || attr.starts_with("notion.member/");
        }
        for (id, edited) in ids {
            if id == WORKSPACE {
                tree = true;
                continue;
            }
            let (mut at, mut want, mut found) = (Some(id.clone()), 1, 0);
            while let Some(here) = at.take() {
                let attrs = self.store.attrs(&here).await.ok()?;
                let kind = s(&attrs, TYPE);
                if let Some(kind @ ("page" | "database")) = kind.as_deref() {
                    if here == id && edited {
                        tree = true;
                        want += 1;
                    }
                    if kind == "database" {
                        want += 1;
                    }
                    pages.insert(here.clone());
                    found += 1;
                    if found >= want {
                        break;
                    }
                }
                at = parent_of(&attrs)
                    .or_else(|| eref(&attrs, COMMENT_TARGET))
                    .or_else(|| eref(&attrs, PROP_DATABASE))
                    .or_else(|| eref(&attrs, VIEW_DATABASE))
                    .filter(|next| next != WORKSPACE);
            }
            if found == 0 {
                return None;
            }
        }
        Some((pages, tree))
    }

    pub async fn undo(&self) -> Result<Json> {
        let entry = self
            .history
            .lock()
            .await
            .entry(author())
            .or_default()
            .0
            .pop();
        let Some(mut entry) = entry else {
            return Ok(json!({ "undone": false }));
        };
        let changes = self.reversing(&entry.inverse, &mut entry.steps).await?;
        self.store.commit(changes.clone()).await?;
        self.history
            .lock()
            .await
            .entry(author())
            .or_default()
            .1
            .push(entry);
        self.notify_changes("undo", &changes).await;
        Ok(json!({ "undone": true }))
    }

    /// `changes`, restamped, to undo or redo a step: each of its text edits
    /// reversed on its own line and merged, so the texts keep what others
    /// typed since; `steps` become the reverses, which the opposite
    /// direction reverses in turn.
    async fn reversing(
        &self,
        changes: &[Change],
        steps: &mut Vec<crate::text::Step>,
    ) -> Result<Vec<Change>> {
        let mut texts = HashMap::new();
        let mut reverses = Vec::with_capacity(steps.len());
        for step in steps.iter().rev() {
            let (text, reverse) = self.store.reverse(step).await?;
            texts.insert(step.block.clone(), text);
            reverses.push(reverse);
        }
        *steps = reverses;
        Ok(restamped(changes)
            .into_iter()
            .map(|change| match change {
                Change::Set(e, attr, _)
                    if attr == TEXT && texts.contains_key(&crate::store::id_of(&e)) =>
                {
                    let text = texts[&crate::store::id_of(&e)].clone();
                    Change::Set(e, attr, Value::String(text))
                }
                change => change,
            })
            .collect())
    }

    pub async fn redo(&self) -> Result<Json> {
        let entry = self
            .history
            .lock()
            .await
            .entry(author())
            .or_default()
            .1
            .pop();
        let Some(mut entry) = entry else {
            return Ok(json!({ "redone": false }));
        };
        let changes = self.reversing(&entry.forward, &mut entry.steps).await?;
        self.store.commit(changes.clone()).await?;
        entry.key = None;
        self.history
            .lock()
            .await
            .entry(author())
            .or_default()
            .0
            .push(entry);
        self.notify_changes("redo", &changes).await;
        Ok(json!({ "redone": true }))
    }

    // ---------------------------------------------------------------
    // Reads
    // ---------------------------------------------------------------

    pub async fn attrs(&self, id: &str) -> Result<Attrs> {
        self.store.attrs(id).await
    }

    async fn exists(&self, id: &str) -> Result<Attrs> {
        let attrs = self.store.attrs(id).await?;
        if !attrs.contains_key(TYPE) {
            bail!("no page or block with id {id}");
        }
        Ok(attrs)
    }

    /// Children of `parent` in order, with their attributes.
    pub async fn children(&self, parent: &str) -> Result<Vec<(String, Attrs)>> {
        let ids = self.store.referrers(PARENT, parent).await?;
        let mut out = Vec::with_capacity(ids.len());
        for id in ids {
            let attrs = self.store.attrs(&id).await?;
            if attrs.contains_key(TYPE) {
                out.push((id, attrs));
            }
        }
        out.sort_by(|a, b| {
            let ka = s(&a.1, ORDER).unwrap_or_default();
            let kb = s(&b.1, ORDER).unwrap_or_default();
            ka.cmp(&kb).then(a.0.cmp(&b.0))
        });
        Ok(out)
    }

    pub async fn live_children(&self, parent: &str) -> Result<Vec<(String, Attrs)>> {
        Ok(self
            .children(parent)
            .await?
            .into_iter()
            .filter(|(_, a)| !b(a, TRASHED))
            .collect())
    }

    /// The chain from the workspace down to `id`, `id` last.
    pub async fn ancestry(&self, id: &str) -> Result<Vec<(String, Attrs)>> {
        let mut chain = Vec::new();
        let mut current = Some(id.to_string());
        let mut guard = 0;
        while let Some(cid) = current {
            if cid == WORKSPACE || guard > 64 {
                break;
            }
            let attrs = self.store.attrs(&cid).await?;
            if !attrs.contains_key(TYPE) {
                break;
            }
            current = parent_of(&attrs);
            chain.push((cid, attrs));
            guard += 1;
        }
        chain.reverse();
        Ok(chain)
    }

    /// Whether `id` or any ancestor is in the trash, or it is detached.
    pub async fn is_hidden(&self, id: &str) -> Result<bool> {
        let chain = self.ancestry(id).await?;
        if chain.iter().any(|(_, a)| b(a, TRASHED)) {
            return Ok(true);
        }
        Ok(match chain.first() {
            Some((_, a)) => parent_of(a).as_deref() != Some(WORKSPACE),
            None => true,
        })
    }

    /// The page or database that contains block `id` (itself if it is one).
    pub async fn container(&self, id: &str) -> Result<Option<String>> {
        let chain = self.ancestry(id).await?;
        Ok(chain
            .iter()
            .rev()
            .find(|(_, a)| matches!(s(a, TYPE).as_deref(), Some("page" | "database")))
            .map(|(id, _)| id.clone()))
    }

    fn summary(id: &str, attrs: &Attrs) -> Json {
        let mut out = json!({
            "id": id,
            "type": s(attrs, TYPE),
            "title": plain(&s(attrs, TEXT).unwrap_or_default()),
            "icon": s(attrs, ICON),
        });
        if board::is_board(attrs) {
            out["layout"] = json!("board");
        }
        out
    }

    pub fn block_json(id: &str, attrs: &Attrs) -> Json {
        let mut out = Map::new();
        out.insert("id".into(), json!(id));
        out.insert("type".into(), json!(s(attrs, TYPE)));
        out.insert("text".into(), json!(s(attrs, TEXT).unwrap_or_default()));
        // The version the text is, for a save typed against it to name.
        if let Some(heads) = s(attrs, crate::text::HEADS) {
            out.insert("heads".into(), json!(heads));
        }
        for (key, attr) in [
            ("language", LANGUAGE),
            ("icon", ICON),
            ("url", URL),
            ("color", COLOR),
            ("caption", CAPTION),
            ("cover", COVER),
        ] {
            if let Some(v) = s(attrs, attr) {
                out.insert(key.into(), json!(v));
            }
        }
        if attrs.contains_key(CHECKED) {
            out.insert("checked".into(), json!(b(attrs, CHECKED)));
        }
        if s(attrs, TYPE).as_deref() == Some("table_row") {
            let text = s(attrs, TEXT).unwrap_or_default();
            out.insert("cells".into(), json!(crate::markdown::table_cells(&text)));
        }
        if s(attrs, TYPE).as_deref() == Some("database") {
            out.insert("inline".into(), json!(b(attrs, DB_INLINE)));
        }
        Json::Object(out)
    }

    /// The content blocks under `parent`, nested; child pages and
    /// databases appear as blocks but are not descended into.
    pub fn block_tree<'a>(&'a self, parent: &'a str) -> BoxFuture<'a, Result<Vec<Json>>> {
        Box::pin(async move {
            let mut out = Vec::new();
            for (id, attrs) in self.live_children(parent).await? {
                let kind = s(&attrs, TYPE).unwrap_or_default();
                let mut block = Self::block_json(&id, &attrs);
                if kind == "page" || kind == "database" {
                    if let Some(obj) = block.as_object_mut() {
                        obj.insert("text".into(), json!(s(&attrs, TEXT).unwrap_or_default()));
                    }
                } else {
                    let children = self.block_tree(&id).await?;
                    block["children"] = json!(children);
                }
                out.push(block);
            }
            Ok(out)
        })
    }

    pub async fn get_page(&self, id: &str, with_blocks: bool) -> Result<Json> {
        let attrs = self.exists(id).await?;
        let kind = s(&attrs, TYPE).unwrap_or_default();
        let chain = self.ancestry(id).await?;
        let breadcrumbs: Vec<Json> = chain
            .iter()
            .filter(|(_, a)| matches!(s(a, TYPE).as_deref(), Some("page" | "database")))
            .map(|(cid, a)| Self::summary(cid, a))
            .collect();
        let mut page = json!({
            "id": id,
            "type": kind,
            "title": s(&attrs, TEXT).unwrap_or_default(),
            "icon": s(&attrs, ICON),
            "cover": s(&attrs, COVER),
            "cover_position": attrs.get(COVER_POSITION).map(to_json),
            "full_width": b(&attrs, FULL_WIDTH),
            "small_text": b(&attrs, SMALL_TEXT),
            "font": s(&attrs, FONT).unwrap_or_else(|| "default".into()),
            "favorite": attrs.contains_key(FAVORITE),
            "locked": b(&attrs, LOCKED),
            "trashed": b(&attrs, TRASHED),
            "parent": parent_of(&attrs),
            "created": int(&attrs, CREATED),
            "edited": int(&attrs, EDITED),
            "breadcrumbs": breadcrumbs,
        });
        // The version the title is, for a rename typed against it to name.
        if let Some(heads) = s(&attrs, crate::text::HEADS) {
            page["heads"] = json!(heads);
        }
        if kind != "page" && kind != "database" {
            page["container"] = json!(self.container(id).await?);
        }
        if board::is_board(&attrs) {
            page["layout"] = json!("board");
            page["blocks"] = json!([]);
            page["items"] = self.board_summary(id).await?;
            page["handoffs"] = self.board_handoffs(id).await?;
        } else if with_blocks && kind == "page" {
            page["blocks"] = json!(self.block_tree(id).await?);
        }
        if kind == "database" {
            page["inline"] = json!(b(&attrs, DB_INLINE));
        }
        // A row of a database carries that database's properties.
        if let Some(parent) = parent_of(&attrs) {
            let pattrs = self.store.attrs(&parent).await?;
            if s(&pattrs, TYPE).as_deref() == Some("database") && kind == "page" {
                let props = self.properties(&parent).await?;
                let values = self.row_values(id, &attrs, &props).await?;
                page["database"] = json!(parent);
                page["properties"] = json!(props.iter().map(|p| p.json()).collect::<Vec<_>>());
                page["values"] = values;
            }
        }
        page["comments"] = match page.get("blocks") {
            Some(Json::Array(blocks)) if !blocks.is_empty() => {
                // The tree just read names the blocks comments can be on.
                fn collect(blocks: &[Json], into: &mut HashSet<String>) {
                    for block in blocks {
                        if matches!(block["type"].as_str(), Some("page" | "database")) {
                            continue;
                        }
                        if let Some(id) = block["id"].as_str() {
                            into.insert(id.to_owned());
                        }
                        if let Some(children) = block["children"].as_array() {
                            collect(children, into);
                        }
                    }
                }
                let mut targets = HashSet::from([id.to_owned()]);
                collect(blocks, &mut targets);
                self.comments_on(&targets).await?
            }
            _ => self.comments_for(id).await?,
        };
        page["backlinks"] = self.backlinks(id).await?;
        Ok(page)
    }

    pub async fn sidebar(&self) -> Result<Json> {
        let ws = self.store.attrs(WORKSPACE).await?;
        let index = self.tree_index().await?;
        let pages = self.page_tree(&index, WORKSPACE, 0).await?;
        let mut favorites: Vec<(i64, Json)> = Vec::new();
        for (id, value) in self.store.scan(FAVORITE).await? {
            if self.is_hidden(&id).await? {
                continue;
            }
            let attrs = self.store.attrs(&id).await?;
            let at = match value {
                Value::SignedInt(i) => i as i64,
                _ => 0,
            };
            let mut summary = Self::summary(&id, &attrs);
            summary["children"] = json!(self.page_tree(&index, &id, 0).await?);
            favorites.push((at, summary));
        }
        favorites.sort_by_key(|(at, _)| *at);
        Ok(json!({
            "workspace": {
                "name": s(&ws, WS_NAME).unwrap_or_else(|| "My Workspace".into()),
                "icon": s(&ws, WS_ICON),
            },
            "favorites": favorites.into_iter().map(|(_, j)| j).collect::<Vec<_>>(),
            "pages": pages,
        }))
    }

    /// For each parent, its children that are pages or databases or hold
    /// one (a page inside a toggle): the only ones the sidebar's tree goes
    /// through. Two scans, rather than reading every block of every page.
    async fn tree_index(&self) -> Result<HashMap<String, Vec<String>>> {
        let parent: HashMap<String, String> = self
            .store
            .scan(PARENT)
            .await?
            .into_iter()
            .filter_map(|(id, v)| match v {
                Value::Entity(e) => Some((id, crate::store::id_of(&e))),
                _ => None,
            })
            .collect();
        let mut keep = HashSet::new();
        for (id, kind) in self.store.scan(TYPE).await? {
            if !matches!(&kind, Value::String(k) if k == "page" || k == "database") {
                continue;
            }
            let mut cur = id;
            while keep.insert(cur.clone()) {
                match parent.get(&cur) {
                    Some(p) => cur = p.clone(),
                    None => break,
                }
            }
        }
        let mut kids: HashMap<String, Vec<String>> = HashMap::new();
        for id in keep {
            if let Some(p) = parent.get(&id) {
                kids.entry(p.clone()).or_default().push(id);
            }
        }
        Ok(kids)
    }

    /// Pages and databases under `parent`, nested. Rows of a database
    /// are left out, as the sidebar leaves them out.
    fn page_tree<'a>(
        &'a self,
        index: &'a HashMap<String, Vec<String>>,
        parent: &'a str,
        depth: usize,
    ) -> BoxFuture<'a, Result<Vec<Json>>> {
        Box::pin(async move {
            if depth > 24 {
                return Ok(Vec::new());
            }
            let mut children = Vec::new();
            for id in index.get(parent).into_iter().flatten() {
                let attrs = self.store.attrs(id).await?;
                if attrs.contains_key(TYPE) && !b(&attrs, TRASHED) {
                    children.push((id.clone(), attrs));
                }
            }
            children.sort_by(|a, b| {
                let ka = s(&a.1, ORDER).unwrap_or_default();
                let kb = s(&b.1, ORDER).unwrap_or_default();
                ka.cmp(&kb).then(a.0.cmp(&b.0))
            });
            let mut out = Vec::new();
            for (id, attrs) in children {
                let kind = s(&attrs, TYPE).unwrap_or_default();
                if kind != "page" && kind != "database" {
                    // Pages nested inside blocks (a toggle) still count.
                    if !matches!(
                        kind.as_str(),
                        "divider" | "image" | "bookmark" | "code" | "board_item"
                    ) {
                        out.extend(self.page_tree(index, &id, depth + 1).await?);
                    }
                    continue;
                }
                let mut summary = Self::summary(&id, &attrs);
                summary["children"] = if kind == "database" || board::is_board(&attrs) {
                    json!([])
                } else {
                    json!(self.page_tree(index, &id, depth + 1).await?)
                };
                out.push(summary);
            }
            Ok(out)
        })
    }

    /// A passage as a related-passage hit: its page, title and excerpt, or
    /// `None` when it is on `page`, in the trash, or detached.
    async fn passage_entry(&self, page: &str, id: &str, text: &str) -> Result<Option<Json>> {
        let chain = self.ancestry(id).await?;
        if chain.first().and_then(|(_, a)| parent_of(a)).as_deref() != Some(WORKSPACE)
            || chain.iter().any(|(_, a)| b(a, TRASHED))
        {
            return Ok(None);
        }
        let Some((owner, attrs)) = chain
            .iter()
            .rev()
            .find(|(_, a)| matches!(s(a, TYPE).as_deref(), Some("page" | "database")))
        else {
            return Ok(None);
        };
        if owner == page {
            return Ok(None);
        }
        Ok(Some(json!({
            "id": owner, "block": id, "title": plain(&s(attrs, TEXT).unwrap_or_default()),
            "excerpt": text.chars().take(240).collect::<String>()
        })))
    }

    pub async fn related_passages(&self, page: &str, draft: &str, semantic: bool) -> Result<Json> {
        use std::collections::BTreeSet;
        fn terms(text: &str) -> BTreeSet<String> {
            const STOP: &str = "about after again also before being could does each from have into just more most only other over should some than that their them then there these they this those through under very want what when where which while will with would your";
            text.split(|c: char| !c.is_alphanumeric())
                .filter(|w| w.chars().count() >= 4)
                .map(str::to_lowercase)
                .filter(|w| !STOP.split_whitespace().any(|s| s == w))
                .collect()
        }
        fn mentions(text: &str) -> BTreeSet<&str> {
            text.split("](page:")
                .skip(1)
                .filter_map(|tail| tail.split_once(')').map(|(id, _)| id))
                .filter(|id| valid_id(id))
                .collect()
        }
        let words = terms(&plain(draft));
        let refs = mentions(draft);
        if draft.trim().is_empty() || (!semantic && refs.is_empty() && words.len() < 2) {
            return Ok(json!([]));
        }
        // Rank on the text alone, then look up where passages live (several
        // reads each) only until three are found that can be shown.
        let mut lexical = Vec::new();
        let mut unranked = Vec::new();
        for (id, value) in self.store.scan(TEXT).await? {
            let Value::String(raw) = value else { continue };
            let text = plain(&raw);
            // The draft's terms already leave out short and stop words.
            let matched: BTreeSet<String> = if words.is_empty() {
                BTreeSet::new()
            } else {
                text.split(|c: char| !c.is_alphanumeric())
                    .filter(|w| w.len() >= 4)
                    .map(str::to_lowercase)
                    .filter(|w| words.contains(w))
                    .collect()
            };
            let direct = refs.contains(id.as_str());
            let shared = !refs.is_disjoint(&mentions(&raw));
            if !direct && !shared && matched.len() < 2 {
                if semantic {
                    unranked.push((id, text));
                }
                continue;
            }
            let reason = if direct {
                "Mentioned here".to_string()
            } else if shared {
                "Links to the same page".to_string()
            } else {
                format!(
                    "Shared words: {}",
                    matched
                        .iter()
                        .take(4)
                        .cloned()
                        .collect::<Vec<_>>()
                        .join(", ")
                )
            };
            lexical.push(((direct, shared, matched.len()), id, text, reason));
        }
        lexical.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        let mut hits = Vec::new();
        for ((direct, shared, matched), id, text, reason) in lexical {
            if hits.len() == 3 {
                break;
            }
            if let Some(mut entry) = self.passage_entry(page, &id, &text).await? {
                entry["reason"] = json!(reason);
                hits.push(((direct, shared, matched, 0), id, entry));
            }
        }
        if hits.len() < 3 && !unranked.is_empty() {
            let mut candidates = Vec::new();
            let mut texts = Vec::new();
            for (id, text) in unranked {
                if text.trim().is_empty() {
                    continue;
                }
                if let Some(entry) = self.passage_entry(page, &id, &text).await?
                    && entry["id"] != json!(id)
                {
                    texts.push(text);
                    candidates.push((id, entry));
                }
            }
            if !candidates.is_empty() {
                let query = plain(draft);
                let scores =
                    tokio::task::spawn_blocking(move || semantic_scores(query, texts)).await??;
                for ((id, mut entry), score) in candidates.into_iter().zip(scores) {
                    if score >= 0.30 {
                        entry["reason"] = json!(format!("Semantic similarity · {score:.3}"));
                        hits.push(((false, false, 0, (score * 1_000_000.0) as i32), id, entry));
                    }
                }
            }
        }
        hits.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        let mut results: Vec<_> = hits.into_iter().take(3).map(|(_, _, hit)| hit).collect();
        self.follow_supersedes(draft, page, &mut results).await?;
        results.truncate(3);
        Ok(json!(results))
    }

    /// Pages whose title or content contains `query`, best first. Every
    /// block's text is scanned, so the tree around the matches is read in a
    /// few scans and walked in memory; walking it query by query cost a
    /// minute of a small container's CPU for a short query.
    pub async fn search(&self, query: &str, limit: usize, page_root: Option<&str>) -> Result<Json> {
        let needle = query.to_lowercase();
        let tree = SearchTree::read(&self.store).await?;
        let matching = std::time::Instant::now();
        // page -> (score, edited, the matching block's snippet and id)
        type Hit = (i32, i64, Option<(String, String)>);
        let mut hits: BTreeMap<String, Hit> = BTreeMap::new();
        for (id, text) in &tree.texts {
            let text = plain(text);
            if !needle.is_empty() && !text.to_lowercase().contains(&needle) {
                continue;
            }
            let Some(page) = tree.container(id) else {
                continue;
            };
            if tree.is_hidden(&page) {
                continue;
            }
            let is_title = page == *id;
            let score = if is_title {
                if text.to_lowercase().starts_with(&needle) {
                    3
                } else {
                    2
                }
            } else {
                1
            };
            if hits.get(&page).map(|(s, ..)| *s >= score).unwrap_or(false) {
                continue;
            }
            if let Some(root) = page_root
                && !tree.ancestry(&page).iter().any(|a| {
                    a == root
                        && matches!(
                            tree.kind.get(a).map(String::as_str),
                            Some("page" | "database")
                        )
                })
            {
                continue;
            }
            let edited = tree.edited.get(&page).copied().unwrap_or(0);
            let matched = (!is_title).then(|| (snippet(&text, &needle), id.clone()));
            hits.insert(page, (score, edited, matched));
        }
        let mut list: Vec<_> = hits.into_iter().collect();
        list.sort_by(|a, b| b.1.0.cmp(&a.1.0).then_with(|| b.1.1.cmp(&a.1.1)));
        crate::timing::stage("search-match", matching, Some(tree.texts.len()));
        let details = std::time::Instant::now();
        let mut out = Vec::new();
        for (page, (_, _, matched)) in list.into_iter().take(limit) {
            let pattrs = self.store.attrs(&page).await?;
            let chain = tree.ancestry(&page);
            let path: Vec<String> = chain
                .iter()
                .rev()
                .skip(1)
                .filter(|a| {
                    matches!(
                        tree.kind.get(*a).map(String::as_str),
                        Some("page" | "database")
                    )
                })
                .map(|a| plain(tree.text.get(a).map(String::as_str).unwrap_or_default()))
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect();
            let mut entry = Self::summary(&page, &pattrs);
            entry["path"] = json!(path.join(" / "));
            entry["edited"] = json!(int(&pattrs, EDITED));
            if let Some((snip, block)) = matched {
                entry["match"] = json!(snip);
                entry["block"] = json!(block);
            }
            out.push(entry);
        }
        crate::timing::stage("search-details", details, Some(out.len()));
        Ok(json!(out))
    }

    /// The search as it was: a walk up the tree, query by query, for every
    /// matching block. Kept to check `search` against.
    #[cfg(test)]
    pub async fn search_reference(
        &self,
        query: &str,
        limit: usize,
        page_root: Option<&str>,
    ) -> Result<Json> {
        let needle = query.to_lowercase();
        let mut hits: BTreeMap<String, (i32, Json)> = BTreeMap::new();
        for (id, value) in self.store.scan(TEXT).await? {
            let Value::String(text) = value else { continue };
            let text = plain(&text);
            if !needle.is_empty() && !text.to_lowercase().contains(&needle) {
                continue;
            }
            let Some(page) = self.container(&id).await? else {
                continue;
            };
            if self.is_hidden(&page).await? {
                continue;
            }
            let is_title = page == id;
            let score = if is_title {
                if text.to_lowercase().starts_with(&needle) {
                    3
                } else {
                    2
                }
            } else {
                1
            };
            if hits.get(&page).map(|(s, _)| *s >= score).unwrap_or(false) {
                continue;
            }
            let pattrs = self.store.attrs(&page).await?;
            let chain = self.ancestry(&page).await?;
            if let Some(root) = page_root
                && !chain.iter().any(|(id, attrs)| {
                    id == root && matches!(s(attrs, TYPE).as_deref(), Some("page" | "database"))
                })
            {
                continue;
            }
            let path: Vec<String> = chain
                .iter()
                .rev()
                .skip(1)
                .filter(|(_, a)| matches!(s(a, TYPE).as_deref(), Some("page" | "database")))
                .map(|(_, a)| plain(&s(a, TEXT).unwrap_or_default()))
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect();
            let mut entry = Self::summary(&page, &pattrs);
            entry["path"] = json!(path.join(" / "));
            entry["edited"] = json!(int(&pattrs, EDITED));
            if !is_title {
                entry["match"] = json!(snippet(&text, &needle));
                entry["block"] = json!(id);
            }
            hits.insert(page, (score, entry));
        }
        let mut list: Vec<(i32, Json)> = hits.into_values().collect();
        list.sort_by(|a, b| {
            b.0.cmp(&a.0).then_with(|| {
                b.1["edited"]
                    .as_i64()
                    .unwrap_or(0)
                    .cmp(&a.1["edited"].as_i64().unwrap_or(0))
            })
        });
        Ok(json!(
            list.into_iter()
                .take(limit)
                .map(|(_, j)| j)
                .collect::<Vec<_>>()
        ))
    }

    pub async fn trash(&self) -> Result<Json> {
        let mut out = Vec::new();
        for id in self.store.having(TRASHED, Value::Boolean(true)).await? {
            let attrs = self.store.attrs(&id).await?;
            let kind = s(&attrs, TYPE).unwrap_or_default();
            if kind != "page" && kind != "database" {
                continue;
            }
            let mut entry = Self::summary(&id, &attrs);
            let chain = self.ancestry(&id).await?;
            entry["path"] = json!(
                chain
                    .iter()
                    .rev()
                    .skip(1)
                    .filter(|(_, a)| matches!(s(a, TYPE).as_deref(), Some("page" | "database")))
                    .map(|(_, a)| plain(&s(a, TEXT).unwrap_or_default()))
                    .collect::<Vec<_>>()
                    .into_iter()
                    .rev()
                    .collect::<Vec<_>>()
                    .join(" / ")
            );
            entry["edited"] = json!(int(&attrs, EDITED));
            out.push(entry);
        }
        out.sort_by_key(|e| -e["edited"].as_i64().unwrap_or(0));
        Ok(json!(out))
    }

    pub async fn backlinks(&self, id: &str) -> Result<Json> {
        let needle = format!("(page:{id})");
        let mut pages = BTreeMap::new();
        for (bid, text) in self.store.page_links().await? {
            if !text.contains(&needle) {
                continue;
            }
            if let Some(page) = self.container(&bid).await?
                && page != id
                && !self.is_hidden(&page).await?
            {
                let attrs = self.store.attrs(&page).await?;
                pages.insert(page.clone(), Self::summary(&page, &attrs));
            }
        }
        Ok(json!(pages.into_values().collect::<Vec<_>>()))
    }

    // ---------------------------------------------------------------
    // Block and page planning
    // ---------------------------------------------------------------

    /// The order key that places a new child of `parent` after `after`
    /// (or before `before`, or at the end).
    async fn slot(
        &self,
        parent: &str,
        after: Option<&str>,
        before: Option<&str>,
        count: usize,
        skip: &HashSet<String>,
    ) -> Result<Vec<String>> {
        let siblings: Vec<(String, String)> = self
            .children(parent)
            .await?
            .into_iter()
            .filter(|(id, _)| !skip.contains(id))
            .map(|(id, a)| (id, s(&a, ORDER).unwrap_or_default()))
            .collect();
        let (lo, hi) = if let Some(after) = after {
            let pos = siblings
                .iter()
                .position(|(id, _)| id == after)
                .ok_or_else(|| anyhow!("{after} is not a child of {parent}"))?;
            (
                Some(siblings[pos].1.clone()),
                siblings.get(pos + 1).map(|(_, k)| k.clone()),
            )
        } else if let Some(before) = before {
            let pos = siblings
                .iter()
                .position(|(id, _)| id == before)
                .ok_or_else(|| anyhow!("{before} is not a child of {parent}"))?;
            (
                pos.checked_sub(1).map(|p| siblings[p].1.clone()),
                Some(siblings[pos].1.clone()),
            )
        } else {
            (siblings.last().map(|(_, k)| k.clone()), None)
        };
        Ok(order::sequence(lo.as_deref(), hi.as_deref(), count))
    }

    async fn check_parent(&self, parent: &str) -> Result<String> {
        if parent == WORKSPACE {
            return Ok("workspace".into());
        }
        let attrs = self.exists(parent).await?;
        Ok(s(&attrs, TYPE).unwrap_or_default())
    }

    /// Changes that mark each of `parents`, and the page containing it, as
    /// just edited, writing each entity once. The workspace root is skipped.
    async fn touch_all(&self, parents: &[String], now: i128) -> Result<Vec<Change>> {
        let mut seen = HashSet::new();
        for parent in parents.iter().filter(|p| p.as_str() != WORKSPACE) {
            seen.insert(parent.clone());
            if let Some(page) = self.container(parent).await? {
                seen.insert(page);
            }
        }
        seen.iter()
            .map(|id| set(id, EDITED, Value::SignedInt(now)))
            .collect()
    }

    /// Changes that mark the page containing `id` as just edited.
    async fn touch(&self, id: &str, now: i128) -> Result<Vec<Change>> {
        let mut out = vec![set(id, EDITED, Value::SignedInt(now))?];
        if let Some(page) = self.container(id).await?
            && page != id
        {
            out.push(set(&page, EDITED, Value::SignedInt(now))?);
        }
        Ok(out)
    }

    fn spec_changes(
        &self,
        spec: &BlockSpec,
        parent: &str,
        key: String,
        now: i128,
        ids: &mut Vec<String>,
        out: &mut Vec<Change>,
    ) -> Result<()> {
        let id = spec.id.clone().unwrap_or_else(new_id);
        ids.push(id.clone());
        out.push(set(&id, TYPE, Value::String(spec.kind.clone()))?);
        out.push(set(&id, PARENT, Value::Entity(entity(parent)?))?);
        out.push(set(&id, ORDER, Value::String(key))?);
        out.push(set(&id, CREATED, Value::SignedInt(now))?);
        out.push(set(&id, EDITED, Value::SignedInt(now))?);
        if let Some(text) = &spec.text {
            out.push(set(&id, TEXT, Value::String(text.clone()))?);
        }
        if spec.kind == "to_do" {
            out.push(set(
                &id,
                CHECKED,
                Value::Boolean(spec.checked.unwrap_or(false)),
            )?);
        }
        for (attr, value) in [
            (LANGUAGE, &spec.language),
            (ICON, &spec.icon),
            (URL, &spec.url),
            (COLOR, &spec.color),
            (CAPTION, &spec.caption),
        ] {
            if let Some(v) = value {
                out.push(set(&id, attr, Value::String(v.clone()))?);
            }
        }
        if spec.kind == "callout" && spec.icon.is_none() {
            out.push(set(&id, ICON, Value::String("💡".into()))?);
        }
        let keys = order::sequence(None, None, spec.children.len());
        for (child, key) in spec.children.iter().zip(keys) {
            self.spec_changes(child, &id, key, now, ids, out)?;
        }
        Ok(())
    }

    pub fn spec_changes_pub(
        &self,
        spec: &BlockSpec,
        parent: &str,
        key: String,
        now: i128,
        ids: &mut Vec<String>,
        out: &mut Vec<Change>,
    ) -> Result<()> {
        self.spec_changes(spec, parent, key, now, ids, out)
    }

    pub fn plan_cover(&self, id: &str, cover: &str) -> Result<Vec<Change>> {
        Ok(vec![str_or_unset(id, COVER, cover)?])
    }

    pub async fn plan_insert(
        &self,
        parent: &str,
        after: Option<&str>,
        before: Option<&str>,
        specs: &[BlockSpec],
    ) -> Result<Plan> {
        let parent_type = self.check_parent(parent).await?;
        if parent_type == "database" {
            bail!("{parent} is a database: add rows with create_row");
        }
        if parent == WORKSPACE && specs.iter().any(|s| s.kind != "page") {
            bail!("only pages can sit at the top of the workspace");
        }
        let now = now_ms();
        let keys = self
            .slot(parent, after, before, specs.len(), &HashSet::new())
            .await?;
        let mut ids = Vec::new();
        let mut changes = Vec::new();
        let mut top = Vec::new();
        for (spec, key) in specs.iter().zip(keys) {
            let before_len = ids.len();
            self.spec_changes(spec, parent, key, now, &mut ids, &mut changes)?;
            top.push(ids[before_len].clone());
        }
        if parent != WORKSPACE {
            changes.extend(self.touch(parent, now).await?);
        }
        Ok(Plan::new(changes, json!({ "ids": top, "all_ids": ids })))
    }

    pub async fn plan_update_block(&self, id: &str, args: &Json) -> Result<Plan> {
        let attrs = self.exists(id).await?;
        let now = now_ms();
        let mut changes = Vec::new();
        let mut fields = Vec::new();
        let mut own_heads = None;
        let mut merged = None;
        if let Some(kind) = args.get("type").and_then(Json::as_str) {
            if !BLOCK_TYPES.contains(&kind) || kind == "database" {
                bail!("cannot turn a block into {kind}");
            }
            let current = s(&attrs, TYPE).unwrap_or_default();
            if current == "database" {
                bail!("a database cannot change type");
            }
            if current != kind
                && [current.as_str(), kind]
                    .iter()
                    .any(|t| t.starts_with("table"))
            {
                bail!(
                    "tables and their rows cannot change type; insert a table from markdown instead"
                );
            }
            changes.push(set(id, TYPE, Value::String(kind.into()))?);
            if kind == "to_do" && !attrs.contains_key(CHECKED) {
                changes.push(set(id, CHECKED, Value::Boolean(false))?);
            }
            if kind == "callout" && !attrs.contains_key(ICON) {
                changes.push(set(id, ICON, Value::String("💡".into()))?);
            }
            fields.push("type");
        }
        if let Some(cells) = args.get("cells").and_then(Json::as_array) {
            if s(&attrs, TYPE).as_deref() != Some("table_row") {
                bail!("only a table_row has cells");
            }
            let cells: Vec<String> = cells
                .iter()
                .map(|c| c.as_str().map_or_else(|| c.to_string(), str::to_owned))
                .collect();
            changes.push(set(
                id,
                TEXT,
                Value::String(crate::markdown::table_row(&cells)),
            )?);
            fields.push("cells");
        }
        for (key, attr) in [
            ("text", TEXT),
            ("title", TEXT),
            ("language", LANGUAGE),
            ("icon", ICON),
            ("url", URL),
            ("color", COLOR),
            ("caption", CAPTION),
            ("cover", COVER),
            ("font", FONT),
        ] {
            match args.get(key) {
                Some(Json::String(v)) => {
                    changes.push(if key == "text" || key == "title" {
                        let (mut text, mut heads) = self.merged_text(id, &attrs, v, args).await?;
                        if args.get("base").is_some() || args.get("base_text").is_some() {
                            merged = Some(text.clone());
                        }
                        if let Some(join) = args.get("join")
                            && let Some((joined, at)) = self.joined_text(&text, join).await?
                        {
                            (text, heads) = self.retyped(id, &text, &joined, at, heads).await?;
                            merged = Some(text.clone());
                        }
                        own_heads = heads;
                        set(id, attr, Value::String(text))?
                    } else {
                        str_or_unset(id, attr, v)?
                    });
                    fields.push(key);
                }
                Some(Json::Null) => {
                    changes.push(unset(id, attr)?);
                    fields.push(key);
                }
                _ => {}
            }
        }
        if let Some(v) = args.get("cover_position").and_then(Json::as_f64) {
            changes.push(set(id, COVER_POSITION, Value::Float(v.clamp(0.0, 100.0)))?);
        }
        for (key, attr) in [
            ("checked", CHECKED),
            ("full_width", FULL_WIDTH),
            ("small_text", SMALL_TEXT),
            ("locked", LOCKED),
        ] {
            if let Some(v) = args.get(key).and_then(Json::as_bool) {
                changes.push(set(id, attr, Value::Boolean(v))?);
                fields.push(key);
            }
        }
        if let Some(v) = args.get("inline").and_then(Json::as_bool) {
            changes.push(set(id, DB_INLINE, Value::Boolean(v))?);
        }
        if let Some(v) = args.get("favorite").and_then(Json::as_bool) {
            changes.push(if v {
                set(id, FAVORITE, Value::SignedInt(now))?
            } else {
                unset(id, FAVORITE)?
            });
        }
        if changes.is_empty() {
            bail!("nothing to update: pass at least one field");
        }
        changes.extend(self.touch(id, now).await?);
        let mut plan = Plan::new(changes, json!({ "id": id }));
        if let Some((own, merged)) = own_heads {
            plan.result["heads"] = json!(own);
            // The version `text` below is, for a writer that shows it.
            plan.result["merged_heads"] = json!(merged);
        }
        // What the block holds once merged with others' saves.
        if let Some(text) = merged {
            plan.result["text"] = json!(text);
        }
        if fields == ["text"] || fields == ["title"] {
            plan.coalesce = Some(format!("text:{id}"));
        }
        Ok(plan)
    }

    /// For a save that appends the block `join.id` (being joined onto this
    /// one) as `join.text`, the text that block holds now and where it
    /// starts in `text`, when others typed in it since this writer read it.
    async fn joined_text(&self, text: &str, join: &Json) -> Result<Option<(String, usize)>> {
        let from = join
            .get("id")
            .and_then(Json::as_str)
            .ok_or_else(|| anyhow!("join needs the id of the block being joined"))?;
        let seen = join
            .get("text")
            .and_then(Json::as_str)
            .ok_or_else(|| anyhow!("join needs the text it appends"))?;
        let now = s(&self.exists(from).await?, TEXT).unwrap_or_default();
        if now == seen || !text.ends_with(seen) {
            return Ok(None);
        }
        Ok(Some((now, text.len() - seen.len())))
    }

    /// `text` with what follows `at` replaced by `joined`, saved on the
    /// version `text` is: a writer's next save of the block is typed on it.
    async fn retyped(
        &self,
        id: &str,
        text: &str,
        joined: &str,
        at: usize,
        heads: Option<(String, String)>,
    ) -> Result<(String, Option<(String, String)>)> {
        let retyped = format!("{}{joined}", &text[..at]);
        let Some((_, merged)) = heads else {
            return Ok((retyped, None));
        };
        let saved = self
            .store
            .merge_text(id, &crate::text::parse_heads(&merged)?, &retyped)
            .await?;
        Ok((saved.text, Some((saved.heads.clone(), saved.heads))))
    }

    /// The text to store for a save of `text`: merged with what others
    /// saved since the version it was typed against, when it names one.
    /// With the heads of the writer's own line and of the merged document,
    /// when the save was merged at the heads it named.
    async fn merged_text(
        &self,
        id: &str,
        attrs: &Attrs,
        text: &str,
        args: &Json,
    ) -> Result<(String, Option<(String, String)>)> {
        use crate::text::{Mode, parse_heads, three_way};
        match self.store.text_mode {
            Mode::Rebase => match args.get("base_text").and_then(Json::as_str) {
                Some(base) => Ok((
                    three_way(base, &s(attrs, TEXT).unwrap_or_default(), text)?,
                    None,
                )),
                None => Ok((text.to_owned(), None)),
            },
            Mode::AmChanges | Mode::AmDoc => match args.get("base").and_then(Json::as_str) {
                Some(base) => {
                    let merged = self.store.merge_text(id, &parse_heads(base)?, text).await?;
                    Ok((merged.text, Some((merged.own, merged.heads))))
                }
                None => Ok((text.to_owned(), None)),
            },
            Mode::Plain => Ok((text.to_owned(), None)),
        }
    }

    pub async fn plan_move(
        &self,
        ids: &[String],
        parent: &str,
        after: Option<&str>,
        before: Option<&str>,
    ) -> Result<Plan> {
        let parent_type = self.check_parent(parent).await?;
        let chain = self.ancestry(parent).await?;
        for id in ids {
            if id == parent || chain.iter().any(|(cid, _)| cid == id) {
                bail!("cannot move {id} inside itself");
            }
            let attrs = self.exists(id).await?;
            let kind = s(&attrs, TYPE).unwrap_or_default();
            if parent == WORKSPACE && kind != "page" && kind != "database" {
                bail!("only pages can sit at the top of the workspace");
            }
            if parent_type == "database" && kind != "page" {
                bail!("only pages can be rows of a database");
            }
        }
        let skip: HashSet<String> = ids.iter().cloned().collect();
        let keys = self.slot(parent, after, before, ids.len(), &skip).await?;
        let now = now_ms();
        let mut parents = vec![parent.to_string()];
        for id in ids {
            if let Some(old) = parent_of(&self.exists(id).await?) {
                parents.push(old);
            }
        }
        let mut changes = self.touch_all(&parents, now).await?;
        for (id, key) in ids.iter().zip(keys) {
            changes.push(set(id, PARENT, Value::Entity(entity(parent)?))?);
            changes.push(set(id, ORDER, Value::String(key))?);
            changes.push(set(id, EDITED, Value::SignedInt(now))?);
        }
        Ok(Plan::new(
            changes,
            json!({ "moved": ids, "parent": parent }),
        ))
    }

    pub async fn plan_trash(&self, id: &str, trashed: bool) -> Result<Plan> {
        let attrs = self.exists(id).await?;
        let now = now_ms();
        let mut changes = vec![
            if trashed {
                set(id, TRASHED, Value::Boolean(true))?
            } else {
                unset(id, TRASHED)?
            },
            set(id, EDITED, Value::SignedInt(now))?,
        ];
        if !trashed {
            // A restored page whose parent is gone lands at the top.
            let parent = parent_of(&attrs);
            let orphaned = match &parent {
                None => true,
                Some(p) if p == WORKSPACE => false,
                Some(p) => {
                    let pa = self.store.attrs(p).await?;
                    !pa.contains_key(TYPE) || self.is_hidden(p).await?
                }
            };
            if orphaned {
                let key = self.slot(WORKSPACE, None, None, 1, &HashSet::new()).await?;
                changes.push(set(id, PARENT, Value::Entity(entity(WORKSPACE)?))?);
                changes.push(set(id, ORDER, Value::String(key[0].clone()))?);
            }
        }
        Ok(Plan::new(changes, json!({ "id": id, "trashed": trashed })))
    }

    /// Every entity under `id`, including properties, views, rows and
    /// comments, `id` first.
    fn subtree<'a>(&'a self, id: &'a str, out: &'a mut Vec<String>) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            out.push(id.to_string());
            for prop in self.store.referrers(PROP_DATABASE, id).await? {
                out.push(prop);
            }
            for view in self.store.referrers(VIEW_DATABASE, id).await? {
                out.push(view);
            }
            for comment in self.store.referrers(COMMENT_TARGET, id).await? {
                out.push(comment);
            }
            for child in self.store.referrers(PARENT, id).await? {
                self.subtree(&child, out).await?;
            }
            Ok(())
        })
    }

    /// Remove blocks and everything under them. Pages go to the trash
    /// with `trash_page`; this deletes outright.
    pub async fn plan_delete(&self, ids: &[String]) -> Result<Plan> {
        let mut all = Vec::new();
        for id in ids {
            self.exists(id).await?;
            self.subtree(id, &mut all).await?;
        }
        let mut changes = Vec::new();
        for id in &all {
            for attr in self.store.attrs(id).await?.keys() {
                changes.push(unset(id, attr)?);
            }
        }
        if let Some(first) = ids.first()
            && let Some(page) = self.container(first).await?
            && !ids.contains(&page)
        {
            changes.push(set(&page, EDITED, Value::SignedInt(now_ms()))?);
        }
        Ok(Plan::new(changes, json!({ "deleted": ids })))
    }

    pub async fn plan_duplicate(&self, id: &str) -> Result<Plan> {
        let attrs = self.exists(id).await?;
        let parent = parent_of(&attrs).ok_or_else(|| anyhow!("{id} has no parent"))?;
        let mut all = Vec::new();
        self.subtree(id, &mut all).await?;
        let map: HashMap<String, String> = all.iter().map(|old| (old.clone(), new_id())).collect();
        let key = self
            .slot(&parent, Some(id), None, 1, &HashSet::new())
            .await?;
        let now = now_ms();
        let mut changes = Vec::new();
        for old in &all {
            let new = &map[old];
            for (attr, value) in self.store.attrs(old).await? {
                let attr = match attr.strip_prefix(CELL_PREFIX) {
                    Some(pid) => map.get(pid).map(|n| cell(n)).unwrap_or(attr),
                    None => attr,
                };
                let value = match value {
                    Value::Entity(e) => {
                        let target = crate::store::id_of(&e);
                        match map.get(&target) {
                            Some(n) => Value::Entity(entity(n)?),
                            None => Value::Entity(e),
                        }
                    }
                    Value::String(text) if attr == VIEW_CONFIG => {
                        let mut text = text;
                        for (o, n) in &map {
                            text = text.replace(o.as_str(), n.as_str());
                        }
                        Value::String(text)
                    }
                    other => other,
                };
                if attr == FAVORITE {
                    continue;
                }
                changes.push(set(new, &attr, value)?);
            }
            changes.push(set(new, CREATED, Value::SignedInt(now))?);
            changes.push(set(new, EDITED, Value::SignedInt(now))?);
        }
        let new_root = map[id].clone();
        changes.push(set(&new_root, ORDER, Value::String(key[0].clone()))?);
        changes.extend(self.touch_all(&[parent], now).await?);
        if matches!(s(&attrs, TYPE).as_deref(), Some("page" | "database")) {
            let title = s(&attrs, TEXT).unwrap_or_default();
            let title = if title.is_empty() {
                "Untitled".to_string()
            } else {
                title
            };
            changes.push(set(&new_root, TEXT, Value::String(format!("{title} (1)")))?);
        }
        Ok(Plan::new(changes, json!({ "id": new_root })))
    }

    // ---------------------------------------------------------------
    // Databases
    // ---------------------------------------------------------------

    pub async fn properties(&self, db: &str) -> Result<Vec<Property>> {
        let mut props = Vec::new();
        for id in self.store.referrers(PROP_DATABASE, db).await? {
            let attrs = self.store.attrs(&id).await?;
            if let Some(prop) = Property::from_attrs(&id, &attrs) {
                props.push(prop);
            }
        }
        props.sort_by(|a, b| {
            (a.kind != "title")
                .cmp(&(b.kind != "title"))
                .then(a.order.cmp(&b.order))
        });
        Ok(props)
    }

    pub async fn views(&self, db: &str) -> Result<Vec<Json>> {
        let mut views = Vec::new();
        for id in self.store.referrers(VIEW_DATABASE, db).await? {
            let attrs = self.store.attrs(&id).await?;
            let Some(name) = s(&attrs, VIEW_NAME) else {
                continue;
            };
            let config: Json = s(&attrs, VIEW_CONFIG)
                .and_then(|c| serde_json::from_str(&c).ok())
                .unwrap_or_else(|| json!({}));
            views.push((
                s(&attrs, VIEW_ORDER).unwrap_or_default(),
                json!({
                    "id": id,
                    "name": name,
                    "type": s(&attrs, VIEW_TYPE).unwrap_or_else(|| "table".into()),
                    "config": config,
                }),
            ));
        }
        views.sort_by(|a, b| a.0.cmp(&b.0));
        Ok(views.into_iter().map(|(_, v)| v).collect())
    }

    async fn find_property(&self, db: &str, key: &str) -> Result<Property> {
        let props = self.properties(db).await?;
        props
            .iter()
            .find(|p| p.id == key)
            .or_else(|| props.iter().find(|p| p.name.eq_ignore_ascii_case(key)))
            .cloned()
            .ok_or_else(|| {
                anyhow!(
                    "no property {key} in database {db}; it has: {}",
                    props
                        .iter()
                        .map(|p| p.name.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                )
            })
    }

    pub async fn row_values(&self, id: &str, attrs: &Attrs, props: &[Property]) -> Result<Json> {
        let mut values = Map::new();
        for prop in props {
            let value = match prop.kind.as_str() {
                "title" => json!(s(attrs, TEXT).unwrap_or_default()),
                "created_time" => json!(int(attrs, CREATED)),
                "last_edited_time" => json!(int(attrs, EDITED)),
                "formula" => Json::Null,
                _ => match attrs.get(&cell(&prop.id)) {
                    None => Json::Null,
                    Some(Value::String(text))
                        if matches!(prop.kind.as_str(), "multi_select" | "date" | "relation") =>
                    {
                        serde_json::from_str(text).unwrap_or(Json::Null)
                    }
                    Some(v) => to_json(v),
                },
            };
            values.insert(prop.id.clone(), value);
        }
        // Formulas read the other values, so they go last.
        for prop in props.iter().filter(|p| p.kind == "formula") {
            let result =
                crate::formula::evaluate(prop.formula.as_deref().unwrap_or(""), props, &values);
            values.insert(prop.id.clone(), result);
        }
        let _ = id;
        Ok(Json::Object(values))
    }

    pub async fn get_database(&self, db: &str) -> Result<Json> {
        let attrs = self.exists(db).await?;
        if s(&attrs, TYPE).as_deref() != Some("database") {
            bail!("{db} is not a database");
        }
        let mut page = self.get_page(db, false).await?;
        page["properties"] = json!(
            self.properties(db)
                .await?
                .iter()
                .map(|p| p.json())
                .collect::<Vec<_>>()
        );
        page["views"] = json!(self.views(db).await?);
        Ok(page)
    }

    /// Rows of `db`, filtered and sorted by `view` (or by the filters and
    /// sorts given), each with every property value.
    pub async fn query_database(&self, db: &str, args: &Json) -> Result<Json> {
        let attrs = self.exists(db).await?;
        if s(&attrs, TYPE).as_deref() != Some("database") {
            bail!("{db} is not a database");
        }
        let props = self.properties(db).await?;
        let views = self.views(db).await?;
        let view = match args.get("view").and_then(Json::as_str) {
            Some(v) => views
                .iter()
                .find(|x| {
                    x["id"] == v
                        || x["name"]
                            .as_str()
                            .is_some_and(|n| n.eq_ignore_ascii_case(v))
                })
                .cloned()
                .ok_or_else(|| anyhow!("no view {v} in database {db}"))?,
            None => views
                .first()
                .cloned()
                .unwrap_or_else(|| json!({ "config": {} })),
        };
        let config = &view["config"];
        let filters = args
            .get("filters")
            .or_else(|| config.get("filters"))
            .cloned()
            .unwrap_or(json!([]));
        let mode = args
            .get("filter_mode")
            .or_else(|| config.get("filter_mode"))
            .and_then(Json::as_str)
            .unwrap_or("and")
            .to_string();
        let sorts = args
            .get("sorts")
            .or_else(|| config.get("sorts"))
            .cloned()
            .unwrap_or(json!([]));
        let search = args
            .get("search")
            .and_then(Json::as_str)
            .unwrap_or("")
            .to_lowercase();

        let mut rows = Vec::new();
        for (id, rattrs) in self.live_children(db).await? {
            if s(&rattrs, TYPE).as_deref() != Some("page") {
                continue;
            }
            let values = self.row_values(&id, &rattrs, &props).await?;
            rows.push((
                s(&rattrs, ORDER).unwrap_or_default(),
                json!({
                    "id": id,
                    "title": s(&rattrs, TEXT).unwrap_or_default(),
                    "icon": s(&rattrs, ICON),
                    "cover": s(&rattrs, COVER),
                    "created": int(&rattrs, CREATED),
                    "edited": int(&rattrs, EDITED),
                    "values": values,
                }),
            ));
        }
        let resolve = |key: &str| -> Option<&Property> {
            props
                .iter()
                .find(|p| p.id == key || p.name.eq_ignore_ascii_case(key))
        };
        let mut kept = Vec::new();
        for (key, row) in rows {
            if !search.is_empty() {
                let hay = row["values"].to_string().to_lowercase();
                if !hay.contains(&search) {
                    continue;
                }
            }
            let results: Vec<bool> = filters
                .as_array()
                .map(|fs| {
                    fs.iter()
                        .filter_map(|f| {
                            let prop = resolve(f["property"].as_str()?)?;
                            Some(crate::filter::matches(prop, &row["values"][&prop.id], f))
                        })
                        .collect()
                })
                .unwrap_or_default();
            let pass = if results.is_empty() {
                true
            } else if mode == "or" {
                results.iter().any(|r| *r)
            } else {
                results.iter().all(|r| *r)
            };
            if pass {
                kept.push((key, row));
            }
        }
        kept.sort_by(|a, b| a.0.cmp(&b.0));
        if let Some(sorts) = sorts.as_array() {
            for sort in sorts.iter().rev() {
                let Some(prop) = sort["property"].as_str().and_then(resolve) else {
                    continue;
                };
                let desc = sort["direction"].as_str() == Some("desc");
                kept.sort_by(|a, b| {
                    let o = crate::filter::compare(
                        prop,
                        &a.1["values"][&prop.id],
                        &b.1["values"][&prop.id],
                    );
                    if desc { o.reverse() } else { o }
                });
            }
        }
        // Titles of related rows, so a caller can show them.
        let mut refs = Map::new();
        for prop in props.iter().filter(|p| p.kind == "relation") {
            for (_, row) in &kept {
                if let Some(list) = row["values"][&prop.id].as_array() {
                    for rid in list.iter().filter_map(Json::as_str) {
                        if !refs.contains_key(rid) {
                            let a = self.store.attrs(rid).await?;
                            if a.contains_key(TYPE) && !b(&a, TRASHED) {
                                refs.insert(rid.into(), Self::summary(rid, &a));
                            }
                        }
                    }
                }
            }
        }
        Ok(json!({
            "database": db,
            "view": view.get("id"),
            "properties": props.iter().map(|p| p.json()).collect::<Vec<_>>(),
            "rows": kept.into_iter().map(|(_, r)| r).collect::<Vec<_>>(),
            "refs": refs,
        }))
    }

    pub async fn plan_create_database(&self, args: &Json) -> Result<Plan> {
        let parent = args
            .get("parent")
            .and_then(Json::as_str)
            .unwrap_or(WORKSPACE)
            .to_string();
        let parent_type = self.check_parent(&parent).await?;
        if parent_type == "database" {
            bail!("a database cannot hold another database");
        }
        let inline =
            args.get("inline").and_then(Json::as_bool).unwrap_or(false) && parent != WORKSPACE;
        let id = match args.get("id").and_then(Json::as_str) {
            Some(i) if valid_id(i) => i.to_string(),
            Some(i) => bail!("invalid id {i}"),
            None => new_id(),
        };
        let after = args.get("after").and_then(Json::as_str);
        let before = args.get("before").and_then(Json::as_str);
        let key = self
            .slot(&parent, after, before, 1, &HashSet::new())
            .await?;
        let now = now_ms();
        let mut changes = vec![
            set(&id, TYPE, Value::String("database".into()))?,
            set(&id, PARENT, Value::Entity(entity(&parent)?))?,
            set(&id, ORDER, Value::String(key[0].clone()))?,
            set(
                &id,
                TEXT,
                Value::String(
                    args.get("title")
                        .and_then(Json::as_str)
                        .unwrap_or("")
                        .into(),
                ),
            )?,
            set(&id, CREATED, Value::SignedInt(now))?,
            set(&id, EDITED, Value::SignedInt(now))?,
            set(&id, DB_INLINE, Value::Boolean(inline))?,
        ];
        if let Some(icon) = args.get("icon").and_then(Json::as_str) {
            changes.push(set(&id, ICON, Value::String(icon.into()))?);
        }
        let mut specs: Vec<Json> = vec![json!({ "name": "Name", "type": "title" })];
        if let Some(Json::Array(list)) = args.get("properties") {
            for p in list {
                if p["type"] == "title" {
                    if let Some(name) = p["name"].as_str() {
                        specs[0]["name"] = json!(name);
                    }
                } else {
                    specs.push(p.clone());
                }
            }
        }
        let keys = order::sequence(None, None, specs.len());
        let mut prop_ids = Vec::new();
        for (spec, key) in specs.iter().zip(keys) {
            let pid = new_id();
            changes.extend(property_changes(&pid, &id, spec, &key)?);
            prop_ids.push(json!({ "id": pid, "name": spec["name"] }));
        }
        let view_type = args.get("view").and_then(Json::as_str).unwrap_or("table");
        if !VIEW_TYPES.contains(&view_type) {
            bail!(
                "unknown view type {view_type}; use one of {}",
                VIEW_TYPES.join(", ")
            );
        }
        let vid = new_id();
        changes.extend(view_changes(
            &vid,
            &id,
            &view_title(view_type),
            view_type,
            &json!({}),
            "i",
        )?);
        if parent != WORKSPACE {
            changes.extend(self.touch(&parent, now).await?);
        }
        Ok(Plan::new(
            changes,
            json!({ "id": id, "properties": prop_ids, "view": vid }),
        ))
    }

    pub async fn plan_add_property(&self, db: &str, args: &Json) -> Result<Plan> {
        let attrs = self.exists(db).await?;
        if s(&attrs, TYPE).as_deref() != Some("database") {
            bail!("{db} is not a database");
        }
        if args["type"] == "title" {
            bail!("a database has exactly one title property");
        }
        let props = self.properties(db).await?;
        let mut spec = args.clone();
        if spec.get("name").and_then(Json::as_str).is_none() {
            spec["name"] = json!(unique_name(
                &props,
                &kind_label(args["type"].as_str().unwrap_or("text"))
            ));
        }
        let after = args.get("after").and_then(Json::as_str);
        let mut keys: Vec<(String, String)> = props
            .iter()
            .map(|p| (p.id.clone(), p.order.clone()))
            .collect();
        keys.sort_by(|a, b| a.1.cmp(&b.1));
        let key = match after.and_then(|a| keys.iter().position(|(id, _)| id == a)) {
            Some(pos) => {
                order::between(Some(&keys[pos].1), keys.get(pos + 1).map(|k| k.1.as_str()))
            }
            None => order::between(keys.last().map(|k| k.1.as_str()), None),
        };
        let pid = new_id();
        let changes = property_changes(&pid, db, &spec, &key)?;
        Ok(Plan::new(
            changes,
            json!({ "id": pid, "name": spec["name"] }),
        ))
    }

    pub async fn plan_update_property(&self, db: &str, key: &str, args: &Json) -> Result<Plan> {
        let prop = self.find_property(db, key).await?;
        let pid = prop.id.clone();
        let mut changes = Vec::new();
        if let Some(name) = args.get("name").and_then(Json::as_str) {
            changes.push(set(&pid, PROP_NAME, Value::String(name.into()))?);
        }
        if let Some(kind) = args.get("type").and_then(Json::as_str) {
            if prop.kind == "title" || kind == "title" {
                bail!("the title property cannot change type");
            }
            if !PROPERTY_TYPES.contains(&kind) {
                bail!(
                    "unknown property type {kind}; use one of {}",
                    PROPERTY_TYPES.join(", ")
                );
            }
            changes.push(set(&pid, PROP_TYPE, Value::String(kind.into()))?);
            // Convert stored values so the column keeps its data.
            changes.extend(self.convert_cells(db, &prop, kind).await?);
            if matches!(kind, "select" | "multi_select" | "status") && prop.options.is_empty() {
                let opts = if kind == "status" {
                    default_status()
                } else {
                    json!([])
                };
                changes.push(set(&pid, PROP_OPTIONS, Value::String(opts.to_string()))?);
            }
        }
        if let Some(opts) = args.get("options") {
            let normalized = normalize_options(opts)?;
            // A renamed option renames the values that use it.
            let renames = option_renames(&prop.options, &normalized);
            if !renames.is_empty() {
                changes.extend(self.rename_option_values(db, &prop, &renames).await?);
            }
            changes.push(set(
                &pid,
                PROP_OPTIONS,
                Value::String(normalized.to_string()),
            )?);
        }
        for (k, attr) in [("format", PROP_FORMAT), ("formula", PROP_FORMULA)] {
            if let Some(v) = args.get(k).and_then(Json::as_str) {
                changes.push(set(&pid, attr, Value::String(v.into()))?);
            }
        }
        if let Some(target) = args.get("relation").and_then(Json::as_str) {
            changes.push(set(&pid, PROP_RELATION, Value::Entity(entity(target)?))?);
        }
        if let Some(after) = args.get("after") {
            let mut props = self.properties(db).await?;
            props.retain(|p| p.id != pid);
            props.sort_by(|a, b| a.order.cmp(&b.order));
            let key = match after
                .as_str()
                .and_then(|a| props.iter().position(|p| p.id == a))
            {
                Some(pos) => order::between(
                    Some(&props[pos].order),
                    props.get(pos + 1).map(|p| p.order.as_str()),
                ),
                None => order::between(None, props.first().map(|p| p.order.as_str())),
            };
            changes.push(set(&pid, PROP_ORDER, Value::String(key))?);
        }
        if changes.is_empty() {
            bail!("nothing to update");
        }
        Ok(Plan::new(changes, json!({ "id": pid })))
    }

    async fn convert_cells(&self, db: &str, prop: &Property, kind: &str) -> Result<Vec<Change>> {
        let mut changes = Vec::new();
        let attr = cell(&prop.id);
        for (row, rattrs) in self.children(db).await? {
            let Some(value) = rattrs.get(&attr) else {
                continue;
            };
            let text = match value {
                Value::String(t) if matches!(prop.kind.as_str(), "multi_select" | "relation") => {
                    serde_json::from_str::<Vec<String>>(t)
                        .map(|v| v.join(", "))
                        .unwrap_or_default()
                }
                Value::String(t) if prop.kind == "date" => serde_json::from_str::<Json>(t)
                    .ok()
                    .and_then(|d| d["start"].as_str().map(str::to_owned))
                    .unwrap_or_default(),
                Value::String(t) => t.clone(),
                Value::Float(f) => format_number(*f),
                Value::Boolean(b) => {
                    if *b {
                        "Yes".into()
                    } else {
                        String::new()
                    }
                }
                other => to_json(other).to_string(),
            };
            let target = Property {
                kind: kind.into(),
                ..prop.clone()
            };
            match coerce(&target, &json!(text)) {
                Ok(Some(v)) => changes.push(set(&row, &attr, v)?),
                _ => changes.push(unset(&row, &attr)?),
            }
        }
        Ok(changes)
    }

    async fn rename_option_values(
        &self,
        db: &str,
        prop: &Property,
        renames: &HashMap<String, String>,
    ) -> Result<Vec<Change>> {
        let mut changes = Vec::new();
        let attr = cell(&prop.id);
        for (row, rattrs) in self.children(db).await? {
            match rattrs.get(&attr) {
                Some(Value::String(t)) if prop.kind == "multi_select" => {
                    let list: Vec<String> = serde_json::from_str(t).unwrap_or_default();
                    let renamed: Vec<String> = list
                        .iter()
                        .map(|v| renames.get(v).cloned().unwrap_or_else(|| v.clone()))
                        .collect();
                    if renamed != list {
                        changes.push(set(&row, &attr, Value::String(json!(renamed).to_string()))?);
                    }
                }
                Some(Value::String(t)) => {
                    if let Some(n) = renames.get(t) {
                        changes.push(set(&row, &attr, Value::String(n.clone()))?);
                    }
                }
                _ => {}
            }
        }
        Ok(changes)
    }

    pub async fn plan_delete_property(&self, db: &str, key: &str) -> Result<Plan> {
        let prop = self.find_property(db, key).await?;
        if prop.kind == "title" {
            bail!("the title property cannot be deleted");
        }
        let mut changes = Vec::new();
        for attr in self.store.attrs(&prop.id).await?.keys() {
            changes.push(unset(&prop.id, attr)?);
        }
        let attr = cell(&prop.id);
        for (row, rattrs) in self.children(db).await? {
            if rattrs.contains_key(&attr) {
                changes.push(unset(&row, &attr)?);
            }
        }
        Ok(Plan::new(changes, json!({ "deleted": prop.id })))
    }

    /// Changes setting `values` (keyed by property name or id) on `row`.
    async fn value_changes(
        &self,
        db: &str,
        row: &str,
        values: &Json,
    ) -> Result<(Vec<Change>, Vec<Change>)> {
        let mut changes = Vec::new();
        let mut option_changes = Vec::new();
        let Some(map) = values.as_object() else {
            return Ok((changes, option_changes));
        };
        let props = self.properties(db).await?;
        let mut added: HashMap<String, Vec<Json>> = HashMap::new();
        for (key, value) in map {
            let prop = props
                .iter()
                .find(|p| &p.id == key)
                .or_else(|| props.iter().find(|p| p.name.eq_ignore_ascii_case(key)))
                .ok_or_else(|| {
                    anyhow!(
                        "no property {key}; this database has: {}",
                        props
                            .iter()
                            .map(|p| p.name.as_str())
                            .collect::<Vec<_>>()
                            .join(", ")
                    )
                })?;
            match prop.kind.as_str() {
                "title" => {
                    changes.push(set(
                        row,
                        TEXT,
                        Value::String(value.as_str().unwrap_or("").into()),
                    )?);
                }
                "created_time" | "last_edited_time" | "formula" => {
                    bail!("{} is computed and cannot be set", prop.name);
                }
                _ => {
                    // Selecting a value that is not an option yet adds it.
                    if matches!(prop.kind.as_str(), "select" | "multi_select" | "status") {
                        let names: Vec<String> = match value {
                            Json::Array(a) => a
                                .iter()
                                .filter_map(|v| v.as_str().map(str::to_owned))
                                .collect(),
                            Json::String(s) if prop.kind == "multi_select" => s
                                .split(',')
                                .map(|x| x.trim().to_string())
                                .filter(|x| !x.is_empty())
                                .collect(),
                            Json::String(s) if !s.is_empty() => vec![s.clone()],
                            _ => vec![],
                        };
                        let list = added
                            .entry(prop.id.clone())
                            .or_insert_with(|| prop.options.clone());
                        for name in names {
                            if !list.iter().any(|o| o["name"] == name.as_str()) {
                                if prop.kind == "status" {
                                    bail!(
                                        "{name} is not a status of {}; it has: {}",
                                        prop.name,
                                        prop.options
                                            .iter()
                                            .filter_map(|o| o["name"].as_str())
                                            .collect::<Vec<_>>()
                                            .join(", ")
                                    );
                                }
                                let color = COLORS[1 + (list.len() % (COLORS.len() - 1))];
                                list.push(json!({ "name": name, "color": color }));
                            }
                        }
                    }
                    match coerce(prop, value)? {
                        Some(v) => changes.push(set(row, &cell(&prop.id), v)?),
                        None => changes.push(unset(row, &cell(&prop.id))?),
                    }
                }
            }
        }
        for (pid, list) in added {
            let prop = props.iter().find(|p| p.id == pid).expect("known property");
            if list.len() != prop.options.len() {
                option_changes.push(set(
                    &pid,
                    PROP_OPTIONS,
                    Value::String(json!(list).to_string()),
                )?);
            }
        }
        Ok((changes, option_changes))
    }

    pub async fn plan_create_row(&self, db: &str, args: &Json) -> Result<Plan> {
        let attrs = self.exists(db).await?;
        if s(&attrs, TYPE).as_deref() != Some("database") {
            bail!("{db} is not a database");
        }
        let id = match args.get("id").and_then(Json::as_str) {
            Some(i) if valid_id(i) => i.to_string(),
            Some(i) => bail!("invalid id {i}"),
            None => new_id(),
        };
        let after = args.get("after").and_then(Json::as_str);
        let before = args.get("before").and_then(Json::as_str);
        let key = self.slot(db, after, before, 1, &HashSet::new()).await?;
        let now = now_ms();
        let mut changes = vec![
            set(&id, TYPE, Value::String("page".into()))?,
            set(&id, PARENT, Value::Entity(entity(db)?))?,
            set(&id, ORDER, Value::String(key[0].clone()))?,
            set(&id, CREATED, Value::SignedInt(now))?,
            set(&id, EDITED, Value::SignedInt(now))?,
            set(
                &id,
                TEXT,
                Value::String(
                    args.get("title")
                        .and_then(Json::as_str)
                        .unwrap_or("")
                        .into(),
                ),
            )?,
        ];
        if let Some(icon) = args.get("icon").and_then(Json::as_str) {
            changes.push(set(&id, ICON, Value::String(icon.into()))?);
        }
        let mut values = args.get("values").cloned().unwrap_or(json!({}));
        // A status starts at its first to-do option unless one is given.
        for prop in self.properties(db).await? {
            let given = values.as_object().is_some_and(|v| {
                v.keys()
                    .any(|k| *k == prop.id || k.eq_ignore_ascii_case(&prop.name))
            });
            if prop.kind != "status" || given {
                continue;
            }
            let first = prop
                .options
                .iter()
                .find(|o| o["group"].as_str().unwrap_or("todo") == "todo")
                .or_else(|| prop.options.first())
                .and_then(|o| o["name"].as_str());
            if let (Some(name), Some(map)) = (first, values.as_object_mut()) {
                map.insert(prop.id.clone(), json!(name));
            }
        }
        let (vals, opts) = self.value_changes(db, &id, &values).await?;
        changes.extend(vals);
        changes.extend(opts);
        changes.push(set(db, EDITED, Value::SignedInt(now))?);
        Ok(Plan::new(changes, json!({ "id": id })))
    }

    pub async fn plan_update_row(&self, row: &str, values: &Json) -> Result<Plan> {
        let attrs = self.exists(row).await?;
        let db = parent_of(&attrs).ok_or_else(|| anyhow!("{row} has no parent"))?;
        let pattrs = self.store.attrs(&db).await?;
        if s(&pattrs, TYPE).as_deref() != Some("database") {
            bail!("{row} is not a row of a database");
        }
        let (mut changes, opts) = self.value_changes(&db, row, values).await?;
        changes.extend(opts);
        let now = now_ms();
        changes.push(set(row, EDITED, Value::SignedInt(now))?);
        let mut plan = Plan::new(changes, json!({ "id": row }));
        if values.as_object().map(|m| m.len()) == Some(1) {
            plan.coalesce = Some(format!(
                "cell:{row}:{}",
                values.as_object().unwrap().keys().next().unwrap()
            ));
        }
        Ok(plan)
    }

    pub async fn plan_add_view(&self, db: &str, args: &Json) -> Result<Plan> {
        let attrs = self.exists(db).await?;
        if s(&attrs, TYPE).as_deref() != Some("database") {
            bail!("{db} is not a database");
        }
        let kind = args.get("type").and_then(Json::as_str).unwrap_or("table");
        if !VIEW_TYPES.contains(&kind) {
            bail!(
                "unknown view type {kind}; use one of {}",
                VIEW_TYPES.join(", ")
            );
        }
        let views = self.views(db).await?;
        let mut last = None;
        for v in self.store.referrers(VIEW_DATABASE, db).await? {
            let a = self.store.attrs(&v).await?;
            let k = s(&a, VIEW_ORDER).unwrap_or_default();
            if last.as_ref().is_none_or(|l: &String| &k > l) {
                last = Some(k);
            }
        }
        let key = order::between(last.as_deref(), None);
        let props = self.properties(db).await?;
        let mut config = args.get("config").cloned().unwrap_or(json!({}));
        if kind == "board"
            && config.get("group_by").is_none()
            && let Some(p) = props
                .iter()
                .find(|p| p.kind == "status")
                .or_else(|| props.iter().find(|p| p.kind == "select"))
        {
            config["group_by"] = json!(p.id);
        }
        if kind == "calendar"
            && config.get("date_property").is_none()
            && let Some(p) = props.iter().find(|p| p.kind == "date")
        {
            config["date_property"] = json!(p.id);
        }
        let name = args
            .get("name")
            .and_then(Json::as_str)
            .map(str::to_owned)
            .unwrap_or_else(|| {
                let base = view_title(kind);
                let mut name = base.clone();
                let mut n = 2;
                while views.iter().any(|v| v["name"] == name.as_str()) {
                    name = format!("{base} {n}");
                    n += 1;
                }
                name
            });
        let vid = new_id();
        let changes = view_changes(&vid, db, &name, kind, &config, &key)?;
        Ok(Plan::new(changes, json!({ "id": vid, "name": name })))
    }

    pub async fn plan_update_view(&self, view: &str, args: &Json) -> Result<Plan> {
        let attrs = self.store.attrs(view).await?;
        if !attrs.contains_key(VIEW_NAME) {
            bail!("no view {view}");
        }
        let mut changes = Vec::new();
        if let Some(name) = args.get("name").and_then(Json::as_str) {
            changes.push(set(view, VIEW_NAME, Value::String(name.into()))?);
        }
        if let Some(kind) = args.get("type").and_then(Json::as_str) {
            if !VIEW_TYPES.contains(&kind) {
                bail!("unknown view type {kind}");
            }
            changes.push(set(view, VIEW_TYPE, Value::String(kind.into()))?);
        }
        if let Some(config) = args.get("config") {
            // Merge: keys given replace, null removes.
            let mut current: Json = s(&attrs, VIEW_CONFIG)
                .and_then(|c| serde_json::from_str(&c).ok())
                .unwrap_or_else(|| json!({}));
            if let (Some(cur), Some(new)) = (current.as_object_mut(), config.as_object()) {
                for (k, v) in new {
                    if v.is_null() {
                        cur.remove(k);
                    } else {
                        cur.insert(k.clone(), v.clone());
                    }
                }
            }
            changes.push(set(view, VIEW_CONFIG, Value::String(current.to_string()))?);
        }
        if changes.is_empty() {
            bail!("nothing to update");
        }
        Ok(Plan::new(changes, json!({ "id": view })))
    }

    pub async fn plan_delete_view(&self, view: &str) -> Result<Plan> {
        let attrs = self.store.attrs(view).await?;
        let db = eref(&attrs, VIEW_DATABASE).ok_or_else(|| anyhow!("no view {view}"))?;
        if self.store.referrers(VIEW_DATABASE, &db).await?.len() <= 1 {
            bail!("a database keeps at least one view");
        }
        let mut changes = Vec::new();
        for attr in attrs.keys() {
            changes.push(unset(view, attr)?);
        }
        Ok(Plan::new(changes, json!({ "deleted": view })))
    }

    // ---------------------------------------------------------------
    // Comments and workspace
    // ---------------------------------------------------------------

    pub async fn comments_for(&self, page: &str) -> Result<Json> {
        let mut targets = HashSet::from([page.to_string()]);
        let mut stack = vec![page.to_string()];
        while let Some(p) = stack.pop() {
            for (id, a) in self.children(&p).await? {
                if !matches!(s(&a, TYPE).as_deref(), Some("page" | "database")) {
                    targets.insert(id.clone());
                    stack.push(id);
                }
            }
        }
        self.comments_on(&targets).await
    }

    /// The comments on any of `targets`, oldest first: one read of every
    /// comment's target rather than one per block.
    async fn comments_on(&self, targets: &HashSet<String>) -> Result<Json> {
        let mut out = Vec::new();
        for (cid, target) in self.store.scan(COMMENT_TARGET).await? {
            let Value::Entity(target) = target else {
                continue;
            };
            let target = crate::store::id_of(&target);
            if !targets.contains(&target) {
                continue;
            }
            let a = self.store.attrs(&cid).await?;
            out.push(json!({
                "id": cid,
                "target": target,
                "text": s(&a, COMMENT_TEXT).unwrap_or_default(),
                "created": int(&a, COMMENT_CREATED),
                "resolved": b(&a, COMMENT_RESOLVED),
            }));
        }
        out.sort_by_key(|c| c["created"].as_i64().unwrap_or(0));
        Ok(json!(out))
    }

    pub async fn plan_add_comment(&self, target: &str, text: &str) -> Result<Plan> {
        self.exists(target).await?;
        if text.trim().is_empty() {
            bail!("a comment needs text");
        }
        let id = new_id();
        let changes = vec![
            set(&id, COMMENT_TARGET, Value::Entity(entity(target)?))?,
            set(&id, COMMENT_TEXT, Value::String(text.into()))?,
            set(&id, COMMENT_CREATED, Value::SignedInt(now_ms()))?,
        ];
        Ok(Plan::new(changes, json!({ "id": id })))
    }

    pub async fn plan_update_comment(&self, id: &str, args: &Json) -> Result<Plan> {
        let a = self.store.attrs(id).await?;
        if !a.contains_key(COMMENT_TARGET) {
            bail!("no comment {id}");
        }
        let mut changes = Vec::new();
        if args.get("delete").and_then(Json::as_bool) == Some(true) {
            for attr in a.keys() {
                changes.push(unset(id, attr)?);
            }
        } else {
            if let Some(t) = args.get("text").and_then(Json::as_str) {
                changes.push(set(id, COMMENT_TEXT, Value::String(t.into()))?);
            }
            if let Some(r) = args.get("resolved").and_then(Json::as_bool) {
                changes.push(set(id, COMMENT_RESOLVED, Value::Boolean(r))?);
            }
        }
        Ok(Plan::new(changes, json!({ "id": id })))
    }

    pub async fn plan_workspace(&self, args: &Json) -> Result<Plan> {
        let mut changes = Vec::new();
        if let Some(n) = args.get("name").and_then(Json::as_str) {
            changes.push(set(WORKSPACE, WS_NAME, Value::String(n.into()))?);
        }
        match args.get("icon") {
            Some(Json::String(i)) => changes.push(str_or_unset(WORKSPACE, WS_ICON, i)?),
            Some(Json::Null) => changes.push(unset(WORKSPACE, WS_ICON)?),
            _ => {}
        }
        Ok(Plan::new(changes, json!({ "ok": true })))
    }
}

/// The parts of the block tree a search needs, read in one scan per
/// attribute.
struct SearchTree {
    kind: HashMap<String, String>,
    parent: HashMap<String, String>,
    trashed: HashSet<String>,
    edited: HashMap<String, i64>,
    /// Every block's text, in the order the store returns it.
    texts: Vec<(String, String)>,
    text: HashMap<String, String>,
}

impl SearchTree {
    async fn read(store: &crate::store::Store) -> Result<Self> {
        let strings = |rows: Vec<(String, Value)>| {
            rows.into_iter()
                .filter_map(|(id, v)| match v {
                    Value::String(s) => Some((id, s)),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        let scan = async |attribute: &str, stage: &'static str| {
            let at = std::time::Instant::now();
            let rows = store.scan(attribute).await?;
            crate::timing::stage(stage, at, Some(rows.len()));
            Ok::<_, anyhow::Error>(rows)
        };
        Ok(Self {
            kind: strings(scan(TYPE, "search-scan-type").await?)
                .into_iter()
                .collect(),
            parent: scan(PARENT, "search-scan-parent")
                .await?
                .into_iter()
                .filter_map(|(id, v)| match v {
                    Value::Entity(e) => Some((id, crate::store::id_of(&e))),
                    _ => None,
                })
                .collect(),
            trashed: scan(TRASHED, "search-scan-trashed")
                .await?
                .into_iter()
                .filter(|(_, v)| matches!(v, Value::Boolean(true)))
                .map(|(id, _)| id)
                .collect(),
            edited: scan(EDITED, "search-scan-edited")
                .await?
                .into_iter()
                .filter_map(|(id, v)| {
                    let n = match v {
                        Value::SignedInt(i) => i as i64,
                        Value::UnsignedInt(u) => u as i64,
                        Value::Float(f) => f as i64,
                        _ => return None,
                    };
                    Some((id, n))
                })
                .collect(),
            text: HashMap::new(),
            texts: strings(scan(TEXT, "search-scan-text").await?),
        }
        .indexed())
    }

    fn indexed(mut self) -> Self {
        self.text = self.texts.iter().cloned().collect();
        self
    }

    /// `id` and its ancestors, root first, as `App::ancestry` walks them:
    /// up to the workspace or the first entity without a type.
    fn ancestry(&self, id: &str) -> Vec<String> {
        let mut chain = Vec::new();
        let mut current = Some(id.to_string());
        while let Some(cid) = current {
            if cid == WORKSPACE || chain.len() > 64 || !self.kind.contains_key(&cid) {
                break;
            }
            current = self.parent.get(&cid).cloned();
            chain.push(cid);
        }
        chain.reverse();
        chain
    }

    fn container(&self, id: &str) -> Option<String> {
        self.ancestry(id).into_iter().rev().find(|a| {
            matches!(
                self.kind.get(a).map(String::as_str),
                Some("page" | "database")
            )
        })
    }

    fn is_hidden(&self, id: &str) -> bool {
        let chain = self.ancestry(id);
        if chain.iter().any(|a| self.trashed.contains(a)) {
            return true;
        }
        match chain.first() {
            Some(first) => self.parent.get(first).map(String::as_str) != Some(WORKSPACE),
            None => true,
        }
    }
}

fn snippet(text: &str, needle: &str) -> String {
    let lower = text.to_lowercase();
    let pos = lower.find(needle).unwrap_or(0);
    let start = text
        .char_indices()
        .map(|(i, _)| i)
        .filter(|i| *i <= pos)
        .rev()
        .nth(40)
        .unwrap_or(0);
    let s: String = text[start..].chars().take(140).collect();
    if start > 0 { format!("…{s}") } else { s }
}

fn view_title(kind: &str) -> String {
    match kind {
        "table" => "Table",
        "board" => "Board",
        "list" => "List",
        "gallery" => "Gallery",
        "calendar" => "Calendar",
        _ => "View",
    }
    .into()
}

fn kind_label(kind: &str) -> String {
    match kind {
        "multi_select" => "Tags".into(),
        "status" => "Status".into(),
        "date" => "Date".into(),
        "checkbox" => "Done".into(),
        "number" => "Number".into(),
        "select" => "Select".into(),
        "url" => "URL".into(),
        "email" => "Email".into(),
        "phone" => "Phone".into(),
        "relation" => "Related".into(),
        "formula" => "Formula".into(),
        "created_time" => "Created".into(),
        "last_edited_time" => "Last edited".into(),
        _ => "Text".into(),
    }
}

fn unique_name(props: &[Property], base: &str) -> String {
    let mut name = base.to_string();
    let mut n = 1;
    while props.iter().any(|p| p.name.eq_ignore_ascii_case(&name)) {
        name = format!("{base} {n}");
        n += 1;
    }
    name
}

pub fn default_status() -> Json {
    json!([
        { "name": "Not started", "color": "default", "group": "todo" },
        { "name": "In progress", "color": "blue", "group": "in_progress" },
        { "name": "Done", "color": "green", "group": "complete" },
    ])
}

fn normalize_options(opts: &Json) -> Result<Json> {
    let Some(list) = opts.as_array() else {
        bail!("options must be a list of {{name, color}}");
    };
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for (i, o) in list.iter().enumerate() {
        let (name, color, group, id) = match o {
            Json::String(n) => (n.clone(), None, None, None),
            Json::Object(m) => (
                m.get("name")
                    .and_then(Json::as_str)
                    .unwrap_or("")
                    .to_string(),
                m.get("color").and_then(Json::as_str).map(str::to_owned),
                m.get("group").and_then(Json::as_str).map(str::to_owned),
                m.get("previous").and_then(Json::as_str).map(str::to_owned),
            ),
            _ => bail!("an option is a name or {{name, color}}"),
        };
        if name.is_empty() || !seen.insert(name.clone()) {
            continue;
        }
        let color = color
            .filter(|c| COLORS.contains(&c.as_str()))
            .unwrap_or_else(|| COLORS[1 + (i % (COLORS.len() - 1))].to_string());
        let mut entry = json!({ "name": name, "color": color });
        if let Some(g) = group {
            entry["group"] = json!(g);
        }
        if let Some(p) = id {
            entry["previous"] = json!(p);
        }
        out.push(entry);
    }
    Ok(json!(out))
}

/// Renames implied by options that carry `previous` (their old name).
fn option_renames(_old: &[Json], new: &Json) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for o in new.as_array().into_iter().flatten() {
        if let (Some(prev), Some(name)) = (o["previous"].as_str(), o["name"].as_str())
            && prev != name
        {
            map.insert(prev.to_string(), name.to_string());
        }
    }
    map
}

fn property_changes(pid: &str, db: &str, spec: &Json, key: &str) -> Result<Vec<Change>> {
    let kind = spec.get("type").and_then(Json::as_str).unwrap_or("text");
    if !PROPERTY_TYPES.contains(&kind) {
        bail!(
            "unknown property type {kind}; use one of {}",
            PROPERTY_TYPES.join(", ")
        );
    }
    let name = spec
        .get("name")
        .and_then(Json::as_str)
        .unwrap_or("Property");
    let mut changes = vec![
        set(pid, PROP_DATABASE, Value::Entity(entity(db)?))?,
        set(pid, PROP_NAME, Value::String(name.into()))?,
        set(pid, PROP_TYPE, Value::String(kind.into()))?,
        set(pid, PROP_ORDER, Value::String(key.into()))?,
    ];
    let options = match spec.get("options") {
        Some(o) => Some(normalize_options(o)?),
        None if kind == "status" => Some(default_status()),
        None if matches!(kind, "select" | "multi_select") => Some(json!([])),
        None => None,
    };
    if let Some(o) = options {
        changes.push(set(pid, PROP_OPTIONS, Value::String(o.to_string()))?);
    }
    if let Some(f) = spec.get("format").and_then(Json::as_str) {
        changes.push(set(pid, PROP_FORMAT, Value::String(f.into()))?);
    }
    if let Some(f) = spec.get("formula").and_then(Json::as_str) {
        changes.push(set(pid, PROP_FORMULA, Value::String(f.into()))?);
    }
    if let Some(r) = spec.get("relation").and_then(Json::as_str) {
        changes.push(set(pid, PROP_RELATION, Value::Entity(entity(r)?))?);
    }
    Ok(changes)
}

fn view_changes(
    vid: &str,
    db: &str,
    name: &str,
    kind: &str,
    config: &Json,
    key: &str,
) -> Result<Vec<Change>> {
    Ok(vec![
        set(vid, VIEW_DATABASE, Value::Entity(entity(db)?))?,
        set(vid, VIEW_NAME, Value::String(name.into()))?,
        set(vid, VIEW_TYPE, Value::String(kind.into()))?,
        set(vid, VIEW_ORDER, Value::String(key.into()))?,
        set(vid, VIEW_CONFIG, Value::String(config.to_string()))?,
    ])
}

pub fn format_number(f: f64) -> String {
    if f.fract() == 0.0 && f.abs() < 1e15 {
        format!("{}", f as i64)
    } else {
        format!("{f}")
    }
}

/// The dialog value storing `value` in a property of `prop`'s type, or
/// `None` to clear it.
pub fn coerce(prop: &Property, value: &Json) -> Result<Option<Value>> {
    if value.is_null() || value == "" {
        return Ok(None);
    }
    Ok(Some(match prop.kind.as_str() {
        "number" => match value {
            Json::Number(n) => Value::Float(n.as_f64().unwrap_or(0.0)),
            Json::String(s) => match s
                .trim()
                .replace(',', "")
                .trim_start_matches('$')
                .parse::<f64>()
            {
                Ok(f) => Value::Float(f),
                Err(_) => return Ok(None),
            },
            _ => bail!("{} takes a number", prop.name),
        },
        "checkbox" => match value {
            Json::Bool(b) => Value::Boolean(*b),
            Json::String(s) => Value::Boolean(matches!(
                s.to_lowercase().as_str(),
                "true" | "yes" | "1" | "x"
            )),
            Json::Number(n) => Value::Boolean(n.as_f64() != Some(0.0)),
            _ => bail!("{} takes true or false", prop.name),
        },
        "multi_select" | "relation" => {
            let list: Vec<String> = match value {
                Json::Array(a) => a
                    .iter()
                    .filter_map(|v| v.as_str().map(str::to_owned))
                    .collect(),
                Json::String(s) => s
                    .split(',')
                    .map(|x| x.trim().to_string())
                    .filter(|x| !x.is_empty())
                    .collect(),
                _ => bail!("{} takes a list", prop.name),
            };
            if list.is_empty() {
                return Ok(None);
            }
            Value::String(json!(list).to_string())
        }
        "date" => {
            let obj = match value {
                Json::String(s) => json!({ "start": s }),
                Json::Object(_) => value.clone(),
                _ => bail!(
                    "{} takes a date like 2026-12-04 or {{start, end}}",
                    prop.name
                ),
            };
            let start = obj["start"].as_str().unwrap_or("");
            if !valid_date(start) {
                if start.is_empty() {
                    return Ok(None);
                }
                bail!("{start} is not a date; use YYYY-MM-DD (optionally THH:MM)");
            }
            if let Some(end) = obj["end"].as_str()
                && !valid_date(end)
            {
                bail!("{end} is not a date");
            }
            Value::String(obj.to_string())
        }
        _ => match value {
            Json::String(s) => Value::String(s.clone()),
            other => Value::String(match other {
                Json::Number(n) => n.to_string(),
                Json::Bool(b) => b.to_string(),
                _ => other.to_string(),
            }),
        },
    }))
}

fn valid_date(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() >= 10
        && b[4] == b'-'
        && b[7] == b'-'
        && b[..4].iter().all(u8::is_ascii_digit)
        && b[5..7].iter().all(u8::is_ascii_digit)
        && b[8..10].iter().all(u8::is_ascii_digit)
}

#[derive(Debug, Clone)]
pub struct Property {
    pub id: String,
    pub name: String,
    pub kind: String,
    pub order: String,
    pub options: Vec<Json>,
    pub format: Option<String>,
    pub formula: Option<String>,
    pub relation: Option<String>,
}

impl Property {
    fn from_attrs(id: &str, attrs: &Attrs) -> Option<Self> {
        Some(Self {
            id: id.to_string(),
            name: s(attrs, PROP_NAME)?,
            kind: s(attrs, PROP_TYPE).unwrap_or_else(|| "text".into()),
            order: s(attrs, PROP_ORDER).unwrap_or_default(),
            options: s(attrs, PROP_OPTIONS)
                .and_then(|o| serde_json::from_str::<Vec<Json>>(&o).ok())
                .unwrap_or_default(),
            format: s(attrs, PROP_FORMAT),
            formula: s(attrs, PROP_FORMULA),
            relation: eref(attrs, PROP_RELATION),
        })
    }

    pub fn json(&self) -> Json {
        let mut out = json!({ "id": self.id, "name": self.name, "type": self.kind });
        if matches!(self.kind.as_str(), "select" | "multi_select" | "status") {
            out["options"] = json!(self.options);
        }
        if let Some(f) = &self.format {
            out["format"] = json!(f);
        }
        if let Some(f) = &self.formula {
            out["formula"] = json!(f);
        }
        if let Some(r) = &self.relation {
            out["relation"] = json!(r);
        }
        out
    }
}
