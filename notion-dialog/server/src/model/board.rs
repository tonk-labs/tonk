//! Boards: pages laid out as a surface of HTML items (see `notion_board`).
//! Each item is a child entity of the board, so it travels with the page
//! through trash, duplicate and delete, and its text is searchable like any
//! block. The board crate decides what a request does; this module stores
//! the result and checks what only the workspace knows: that a card's
//! target exists, and who stamped what.
use super::*;
use notion_board::{Change as BoardChange, Item, Kind};

/// Largest item accepted, as serialized JSON (a frame's HTML included).
const MAX_ITEM: usize = 512 * 1024;

pub(crate) fn is_board(attrs: &Attrs) -> bool {
    s(attrs, LAYOUT).as_deref() == Some("board")
}

impl App {
    async fn board_attrs(&self, id: &str) -> Result<Attrs> {
        let attrs = self.exists(id).await?;
        if !is_board(&attrs) {
            bail!("{id} is not a board");
        }
        Ok(attrs)
    }

    /// The board's items with the entities that hold them.
    async fn board_items(&self, board: &str) -> Result<Vec<(String, Item)>> {
        let mut out = Vec::new();
        for (entity, a) in self.children(board).await? {
            if s(&a, TYPE).as_deref() != Some("board_item") {
                continue;
            }
            if let Some(item) = s(&a, BOARD_ITEM).and_then(|j| serde_json::from_str(&j).ok()) {
                out.push((entity, item));
            }
        }
        Ok(out)
    }

    /// Every item on a board, each stamp with its author's name.
    pub async fn get_board(&self, id: &str) -> Result<Json> {
        let attrs = self.board_attrs(id).await?;
        let mut items = Vec::new();
        for (_, item) in self.board_items(id).await? {
            let mut json = serde_json::to_value(&item)?;
            if let Some(author) = &item.author
                && let Some(member) = self.member(author).await?
            {
                json["author_name"] = json!(member.name);
            }
            items.push(json);
        }
        Ok(json!({
            "id": id,
            "title": s(&attrs, TEXT).unwrap_or_default(),
            "items": items,
        }))
    }

    /// What is on a board, without HTML: for agents and page readers.
    pub(crate) async fn board_summary(&self, id: &str) -> Result<Json> {
        let mut out = Vec::new();
        for (_, item) in self.board_items(id).await? {
            let mut entry = serde_json::to_value(&item)?;
            if let Some(map) = entry.as_object_mut()
                && map.remove("html").is_some()
            {
                map.insert("has_html".into(), json!(true));
            }
            if let Some(target) = &item.target {
                let t = self.store.attrs(target).await?;
                entry["target_title"] = json!(plain(&s(&t, TEXT).unwrap_or_default()));
            }
            out.push(entry);
        }
        Ok(json!(out))
    }

    pub async fn plan_add_to_board(&self, id: &str, args: &Json) -> Result<Plan> {
        self.board_attrs(id).await?;
        let existing = self.board_items(id).await?;
        let items: Vec<Item> = existing.iter().map(|(_, i)| i.clone()).collect();
        let author = author();
        let (changes, ids) = notion_board::add(
            &items,
            args,
            Some(author.as_str()).filter(|a| !a.is_empty()),
            new_id,
        )?;
        let mut plan = self.plan_board_changes(id, &existing, changes).await?;
        plan.result = json!({ "id": id, "ids": ids });
        Ok(plan)
    }

    pub async fn plan_update_board(&self, id: &str, args: &Json) -> Result<Plan> {
        self.board_attrs(id).await?;
        let existing = self.board_items(id).await?;
        let items: Vec<Item> = existing.iter().map(|(_, i)| i.clone()).collect();
        let changes = notion_board::update(&items, args)?;
        let mut plan = self.plan_board_changes(id, &existing, changes).await?;
        plan.result = json!({ "id": id });
        Ok(plan)
    }

    /// Put the items of a saved board version back and remove the rest, as
    /// one undoable step.
    pub(crate) async fn plan_restore_board(
        &self,
        id: &str,
        page: &Attrs,
        saved: &Json,
    ) -> Result<Plan> {
        let existing = self.board_items(id).await?;
        let mut changes: Vec<BoardChange> = Vec::new();
        let mut keep = HashSet::new();
        for item in saved["items"].as_array().into_iter().flatten() {
            let item: Item = serde_json::from_value(item.clone())?;
            keep.insert(item.id.clone());
            if existing.iter().any(|(_, i)| *i == item) {
                continue;
            }
            changes.push(BoardChange::Put(Box::new(item)));
        }
        for (_, item) in &existing {
            if !keep.contains(&item.id) {
                changes.push(BoardChange::Remove(item.id.clone()));
            }
        }
        let mut plan = self.plan_board_changes(id, &existing, changes).await?;
        if saved["title"].as_str() != s(page, TEXT).as_deref() {
            plan.changes.push(set(
                id,
                TEXT,
                Value::String(saved["title"].as_str().unwrap_or_default().into()),
            )?);
        }
        plan.result = json!({ "id": id });
        Ok(plan)
    }

    /// Store the board crate's changes as one undoable step.
    async fn plan_board_changes(
        &self,
        id: &str,
        existing: &[(String, Item)],
        board_changes: Vec<BoardChange>,
    ) -> Result<Plan> {
        let entities: HashMap<&str, &str> = existing
            .iter()
            .map(|(e, i)| (i.id.as_str(), e.as_str()))
            .collect();
        let mut changes = Vec::new();
        for change in board_changes {
            match change {
                BoardChange::Put(item) => {
                    let json = serde_json::to_string(&item)?;
                    if json.len() > MAX_ITEM {
                        bail!("{}: item is larger than {MAX_ITEM} bytes", item.id);
                    }
                    let entity = match entities.get(item.id.as_str()) {
                        Some(entity) => entity.to_string(),
                        None => {
                            let entity = new_id();
                            changes.push(set(&entity, TYPE, Value::String("board_item".into()))?);
                            changes.push(set(
                                &entity,
                                PARENT,
                                Value::Entity(crate::store::entity(id)?),
                            )?);
                            changes.push(set(&entity, BOARD_KEY, Value::String(item.id.clone()))?);
                            entity
                        }
                    };
                    changes.push(set(&entity, BOARD_ITEM, Value::String(json))?);
                    let text = match item.kind {
                        Kind::Stamp => item.emoji.clone().unwrap_or_default(),
                        _ => plain(item.text.as_deref().unwrap_or_default()),
                    };
                    changes.push(str_or_unset(&entity, TEXT, &text)?);
                    match &item.target {
                        Some(target) => {
                            if self.exists(target).await.is_err() {
                                bail!("{}: no page or block {target} to show", item.id);
                            }
                            changes.push(set(
                                &entity,
                                BOARD_TARGET,
                                Value::Entity(crate::store::entity(target)?),
                            )?);
                        }
                        None => changes.push(unset(&entity, BOARD_TARGET)?),
                    }
                }
                BoardChange::Remove(key) => {
                    let Some(entity) = entities.get(key.as_str()) else {
                        continue;
                    };
                    for attr in self.store.attrs(entity).await?.keys() {
                        changes.push(unset(entity, attr)?);
                    }
                }
            }
        }
        if !changes.is_empty() {
            changes.extend(self.touch(id, now_ms()).await?);
        }
        Ok(Plan::new(changes, Json::Null))
    }
}
