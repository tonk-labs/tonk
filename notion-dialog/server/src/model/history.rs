//! Page content projection of page text from the local branch's committed claims.
//! Parent links are historical too: moved and deleted blocks belong in older versions.
use super::*;
use crate::store::id_of;
use dialog_corpus::history::Record;

fn blocks(
    parent: &str,
    nodes: &HashMap<String, Attrs>,
    visiting: &mut HashSet<String>,
) -> Vec<Json> {
    if !visiting.insert(parent.to_owned()) {
        return Vec::new();
    }
    let mut children: Vec<_> = nodes
        .iter()
        .filter(|(_, attrs)| {
            parent_of(attrs).as_deref() == Some(parent)
                && attrs.contains_key(TYPE)
                && !b(attrs, TRASHED)
        })
        .collect();
    children.sort_by_key(|(id, attrs)| (s(attrs, ORDER), *id));
    let result = children
        .into_iter()
        .map(|(id, attrs)| {
            let mut block = App::block_json(id, attrs);
            block["order"] = json!(s(attrs, ORDER));
            if !matches!(block["type"].as_str(), Some("page" | "database")) {
                block["children"] = json!(blocks(id, nodes, visiting));
            }
            block
        })
        .collect();
    visiting.remove(parent);
    result
}

/// The canvas records of table `id` as they stood in `nodes`, by record id.
fn table_records(id: &str, nodes: &HashMap<String, Attrs>) -> Vec<Json> {
    let mut records: Vec<(String, Json)> = nodes
        .values()
        .filter(|attrs| {
            parent_of(attrs).as_deref() == Some(id) && s(attrs, TYPE).as_deref() == Some("shape")
        })
        .filter_map(|attrs| {
            let record: Json = serde_json::from_str(&s(attrs, SHAPE_RECORD)?).ok()?;
            Some((s(attrs, SHAPE_KEY)?, record))
        })
        .collect();
    records.sort_by(|a, b| a.0.cmp(&b.0));
    records.into_iter().map(|(_, r)| r).collect()
}

/// The items of board `id` as they stood in `nodes`, by item id.
fn board_items(id: &str, nodes: &HashMap<String, Attrs>) -> Vec<Json> {
    let mut items: Vec<(String, Json)> = nodes
        .values()
        .filter(|attrs| {
            parent_of(attrs).as_deref() == Some(id)
                && s(attrs, TYPE).as_deref() == Some("board_item")
        })
        .filter_map(|attrs| {
            let item: Json = serde_json::from_str(&s(attrs, BOARD_ITEM)?).ok()?;
            Some((s(attrs, BOARD_KEY)?, item))
        })
        .collect();
    items.sort_by(|a, b| a.0.cmp(&b.0));
    items.into_iter().map(|(_, i)| i).collect()
}

impl App {
    pub async fn page_history(
        &self,
        id: &str,
        requested: Option<&str>,
        structured: bool,
    ) -> Result<Json> {
        if s(&self.attrs(id).await?, TYPE).as_deref() != Some("page") || self.is_hidden(id).await? {
            bail!("no visible page with id {id}");
        }
        let table = super::table::is_table(&self.attrs(id).await?);
        let board = super::board::is_board(&self.attrs(id).await?);
        let history = self.store.block_history().await?;
        let mut edges: HashMap<String, Vec<String>> = HashMap::new();
        let mut subpages = HashSet::new();
        for (_, record) in history.iter() {
            let claim = record.claim();
            if claim.the.as_str() == TYPE
                && matches!(&claim.is, Value::String(kind) if kind == "page" || kind == "database")
            {
                subpages.insert(id_of(&claim.of));
            }
            if claim.the.as_str() == PARENT
                && let Value::Entity(parent) = &claim.is
            {
                edges
                    .entry(id_of(parent))
                    .or_default()
                    .push(id_of(&claim.of));
            }
        }
        let mut relevant = HashSet::new();
        let mut pending = vec![id.to_owned()];
        // A page's body shows a child page as a link, not its content.
        while let Some(node) = pending.pop() {
            if relevant.insert(node.clone()) && (node == id || !subpages.contains(&node)) {
                pending.extend(edges.remove(&node).unwrap_or_default());
            }
        }
        let mut page_records = Vec::new();
        for (version, record) in history.iter() {
            if relevant.contains(&id_of(&record.claim().of)) {
                page_records.push((*version, record.clone()));
            }
        }
        let mut records = page_records.into_iter().peekable();
        let mut nodes: HashMap<String, Attrs> = HashMap::new();
        let mut versions = Vec::new();
        let mut previous = None;
        // Each origin is one writer: look its member up once.
        let mut authors: HashMap<_, Json> = HashMap::new();
        while let Some((version, _)) = records.peek() {
            let version = *version;
            while let Some((_, record)) = records.next_if(|(v, _)| *v == version) {
                let asserted = matches!(record, Record::Assert(_));
                let claim = record.claim();
                let attrs = nodes.entry(id_of(&claim.of)).or_default();
                let key = claim.the.as_str();
                if asserted {
                    attrs.insert(key.to_owned(), claim.is.clone());
                } else if attrs.get(key) == Some(&claim.is) {
                    attrs.remove(key);
                }
            }
            let Some(page) = nodes.get(id) else { continue };
            if s(page, TYPE).as_deref() != Some("page") {
                continue;
            }
            let title = s(page, TEXT).unwrap_or_default();
            // A drafting table's version is its canvas records; a document's
            // is its body as markdown.
            let (tree, body) = if board {
                let items = board_items(id, &nodes);
                let body = Json::Array(items.clone()).to_string();
                (Json::Array(items), body)
            } else if table {
                let records = table_records(id, &nodes);
                let body = Json::Array(records.clone()).to_string();
                (Json::Array(records), body)
            } else {
                let tree = blocks(id, &nodes, &mut HashSet::new());
                let body = crate::markdown::export(&tree);
                (json!(tree), body)
            };
            let content = (title, body);
            if previous.as_ref() == Some(&content) {
                continue;
            }
            let revision = version.to_string();
            let author = match authors.get(&version.origin) {
                Some(a) => a.clone(),
                None => {
                    let a = match self.store.issuer(&version).await? {
                        Some(did) => match self.member_by_key(&did).await? {
                            Some((id, name)) => json!({"id": id, "name": name}),
                            None => Json::Null,
                        },
                        None => Json::Null,
                    };
                    authors.insert(version.origin, a.clone());
                    a
                }
            };
            let mut row = json!({"revision":revision,"edited":int(page,EDITED),"title":content.0,"author":author});
            if requested == Some(&revision) {
                if board {
                    row["items"] = tree;
                } else if table {
                    row["records"] = tree;
                } else if structured {
                    row["blocks"] = json!(tree);
                } else {
                    row["markdown"] = json!(content.1);
                }
                return Ok(row);
            }
            previous = Some(content);
            versions.push(row);
        }
        if requested.is_some() {
            bail!("unknown content revision for page {id}");
        }
        versions.reverse();
        Ok(json!({"versions":versions}))
    }
}

impl App {
    pub async fn plan_restore_version(
        &self,
        id: &str,
        revision: &str,
        expected: &str,
    ) -> Result<Plan> {
        let page = self.exists(id).await?;
        if b(&page, LOCKED) {
            bail!("unlock the page before restoring a version");
        }
        let list = self.page_history(id, None, false).await?;
        if list["versions"][0]["revision"].as_str() != Some(expected) {
            bail!("the page has changed; reopen version history before restoring");
        }
        let mut plan = Plan::new(Vec::new(), json!({"id":id}));
        if revision == expected {
            return Ok(plan);
        }
        let saved = self.page_history(id, Some(revision), true).await?;
        if super::table::is_table(&page) {
            return self.plan_restore_table(id, &page, &saved).await;
        }
        if super::board::is_board(&page) {
            return self.plan_restore_board(id, &page, &saved).await;
        }
        let now = now_ms();
        let mut retained = HashSet::new();
        let mut pending = vec![(id.to_owned(), &saved["blocks"])];
        while let Some((parent, children)) = pending.pop() {
            for block in children.as_array().into_iter().flatten() {
                let source = block["id"]
                    .as_str()
                    .ok_or_else(|| anyhow!("missing historical block id"))?;
                // Embedded pages are independent documents with their own histories.
                if matches!(block["type"].as_str(), Some("page" | "database")) {
                    continue;
                }
                let mut attrs = self.attrs(source).await?;
                let target = if attrs.contains_key(TYPE)
                    && self.container(source).await?.as_deref() != Some(id)
                {
                    // A block since moved to another document belongs to that document.
                    attrs.clear();
                    new_id()
                } else {
                    source.to_owned()
                };
                retained.insert(target.clone());
                let mut desired = Attrs::new();
                desired.insert(PARENT.into(), Value::Entity(entity(&parent)?));
                for (key, attr) in [
                    ("type", TYPE),
                    ("order", ORDER),
                    ("text", TEXT),
                    ("language", LANGUAGE),
                    ("icon", ICON),
                    ("url", URL),
                    ("color", COLOR),
                    ("caption", CAPTION),
                    ("cover", COVER),
                ] {
                    if let Some(value) = block[key].as_str() {
                        desired.insert(attr.into(), Value::String(value.into()));
                    }
                }
                if let Some(checked) = block["checked"].as_bool() {
                    desired.insert(CHECKED.into(), Value::Boolean(checked));
                }
                let start = plan.changes.len();
                for attr in [
                    TYPE, PARENT, ORDER, TEXT, LANGUAGE, ICON, URL, COLOR, CAPTION, COVER, CHECKED,
                    TRASHED,
                ] {
                    if attrs.get(attr) != desired.get(attr) {
                        plan.changes.push(match desired.get(attr) {
                            Some(value) => set(&target, attr, value.clone())?,
                            None => unset(&target, attr)?,
                        });
                    }
                }
                if !attrs.contains_key(CREATED) {
                    plan.changes
                        .push(set(&target, CREATED, Value::SignedInt(now))?);
                }
                if plan.changes.len() != start {
                    plan.changes
                        .push(set(&target, EDITED, Value::SignedInt(now))?);
                }
                pending.push((target, &block["children"]));
            }
        }
        let mut parents = vec![id.to_owned()];
        while let Some(parent) = parents.pop() {
            for (child, attrs) in self.children(&parent).await? {
                if b(&attrs, TRASHED) && !retained.contains(&child) {
                    continue;
                }
                if matches!(s(&attrs, TYPE).as_deref(), Some("page" | "database")) {
                    if parent != id && !retained.contains(&parent) {
                        plan.changes
                            .push(set(&child, PARENT, Value::Entity(entity(id)?))?);
                    }
                } else {
                    if !retained.contains(&child) {
                        plan.changes
                            .push(set(&child, TRASHED, Value::Boolean(true))?);
                    }
                    parents.push(child);
                }
            }
        }
        if saved["title"].as_str() != s(&page, TEXT).as_deref() {
            plan.changes.push(set(
                id,
                TEXT,
                Value::String(saved["title"].as_str().unwrap_or_default().into()),
            )?);
        }
        if !plan.changes.is_empty() {
            plan.changes.push(set(id, EDITED, Value::SignedInt(now))?);
        }
        Ok(plan)
    }
}
