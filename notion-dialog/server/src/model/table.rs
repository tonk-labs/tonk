//! Drafting tables: pages laid out as a canvas. Each canvas record (a shape
//! or a binding between shapes) is a child entity of the table, so it
//! travels with the page through trash, duplicate and delete, and its text
//! is searchable like any block.
use super::*;

/// Largest canvas record accepted, as serialized JSON.
const MAX_RECORD: usize = 256 * 1024;

/// Sizes and spacing for items agents add, matching the canvas defaults.
const NOTE_SIZE: f64 = 200.0;
const CARD_W: f64 = 300.0;
const CARD_H: f64 = 168.0;
const GAP: f64 = 40.0;
const NOTE_COLORS: &[&str] = &[
    "black",
    "grey",
    "light-violet",
    "violet",
    "blue",
    "light-blue",
    "yellow",
    "orange",
    "green",
    "light-green",
    "light-red",
    "red",
    "white",
];

/// A shape's page bounds (x, y, w, h), from its own size or the default
/// note size.
fn bounds(record: &Json) -> Option<(f64, f64, f64, f64)> {
    if record["typeName"] != "shape" {
        return None;
    }
    let props = &record["props"];
    let scale = props["scale"].as_f64().unwrap_or(1.0);
    let w = props["w"].as_f64().unwrap_or(NOTE_SIZE * scale);
    let h = props["h"]
        .as_f64()
        .unwrap_or((NOTE_SIZE + props["growY"].as_f64().unwrap_or(0.0)) * scale);
    Some((record["x"].as_f64()?, record["y"].as_f64()?, w, h))
}

/// Text as canvas rich text: one paragraph per line.
fn rich_text(text: &str) -> Json {
    let paragraphs: Vec<Json> = text
        .split('\n')
        .map(|line| {
            if line.is_empty() {
                json!({ "type": "paragraph" })
            } else {
                json!({ "type": "paragraph", "content": [{ "type": "text", "text": line }] })
            }
        })
        .collect();
    json!({ "type": "doc", "content": paragraphs })
}

pub(crate) fn is_table(attrs: &Attrs) -> bool {
    s(attrs, LAYOUT).as_deref() == Some("table")
}

/// The plain text a record shows: rich text paragraphs, a frame's name.
fn record_text(record: &Json) -> String {
    fn walk(node: &Json, out: &mut String) {
        if let Some(text) = node.get("text").and_then(Json::as_str) {
            out.push_str(text);
        }
        if let Some(children) = node.get("content").and_then(Json::as_array) {
            let block = matches!(
                node.get("type").and_then(Json::as_str),
                Some("doc" | "bulletList" | "orderedList" | "listItem")
            );
            for child in children {
                if block && !out.is_empty() && !out.ends_with('\n') {
                    out.push('\n');
                }
                walk(child, out);
            }
        }
    }
    let props = &record["props"];
    let mut out = String::new();
    walk(&props["richText"], &mut out);
    for key in ["text", "name"] {
        if let Some(text) = props.get(key).and_then(Json::as_str) {
            if !out.is_empty() {
                out.push('\n');
            }
            out.push_str(text);
        }
    }
    out.trim().to_string()
}

impl App {
    async fn table_attrs(&self, id: &str) -> Result<Attrs> {
        let attrs = self.exists(id).await?;
        if !is_table(&attrs) {
            bail!("{id} is not a drafting table");
        }
        Ok(attrs)
    }

    /// The table's records keyed by canvas id, with their entity ids.
    async fn table_shapes(&self, table: &str) -> Result<Vec<(String, String, Attrs)>> {
        Ok(self
            .children(table)
            .await?
            .into_iter()
            .filter(|(_, a)| s(a, TYPE).as_deref() == Some("shape"))
            .filter_map(|(id, a)| Some((s(&a, SHAPE_KEY)?, id, a)))
            .collect())
    }

    /// Every canvas record of a drafting table, for the canvas to load.
    pub async fn get_table(&self, id: &str) -> Result<Json> {
        let attrs = self.table_attrs(id).await?;
        let mut records = Vec::new();
        for (_, _, a) in self.table_shapes(id).await? {
            if let Some(record) = s(&a, SHAPE_RECORD) {
                records.push(serde_json::from_str::<Json>(&record)?);
            }
        }
        Ok(json!({
            "id": id,
            "title": s(&attrs, TEXT).unwrap_or_default(),
            "records": records,
        }))
    }

    /// What is on a table, without canvas geometry: for agents and page
    /// readers.
    pub(crate) async fn table_summary(&self, id: &str) -> Result<Json> {
        let mut out = Vec::new();
        for (key, _, a) in self.table_shapes(id).await? {
            let record: Json = s(&a, SHAPE_RECORD)
                .and_then(|r| serde_json::from_str(&r).ok())
                .unwrap_or(Json::Null);
            if record["typeName"] != "shape" {
                continue;
            }
            let mut entry = json!({ "id": key, "kind": record["type"] });
            if let Some((x, y, w, h)) = bounds(&record) {
                entry["x"] = json!(x.round());
                entry["y"] = json!(y.round());
                entry["w"] = json!(w.round());
                entry["h"] = json!(h.round());
            }
            if let Some(text) = s(&a, TEXT) {
                entry["text"] = json!(text);
            }
            if let Some(target) = eref(&a, SHAPE_TARGET) {
                let t = self.store.attrs(&target).await?;
                entry["target_title"] = json!(plain(&s(&t, TEXT).unwrap_or_default()));
                entry["target"] = json!(target);
            }
            out.push(entry);
        }
        Ok(json!(out))
    }

    /// Put canvas records (insert or replace by record id) and remove
    /// others, as one undoable step.
    pub async fn plan_update_table(&self, id: &str, args: &Json) -> Result<Plan> {
        self.plan_table_records(id, args, true).await
    }

    /// Put the records of a saved table version back and remove the rest,
    /// as one undoable step. A card whose corpus item no longer exists is
    /// kept and shows as missing.
    pub(crate) async fn plan_restore_table(
        &self,
        id: &str,
        page: &Attrs,
        saved: &Json,
    ) -> Result<Plan> {
        let records = saved["records"].as_array().cloned().unwrap_or_default();
        let keep: HashSet<&str> = records.iter().filter_map(|r| r["id"].as_str()).collect();
        let remove: Vec<String> = self
            .table_shapes(id)
            .await?
            .into_iter()
            .map(|(key, _, _)| key)
            .filter(|key| !keep.contains(key.as_str()))
            .collect();
        let mut plan = self
            .plan_table_records(id, &json!({ "put": records, "remove": remove }), false)
            .await?;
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

    async fn plan_table_records(&self, id: &str, args: &Json, strict: bool) -> Result<Plan> {
        self.table_attrs(id).await?;
        let existing: HashMap<String, String> = self
            .table_shapes(id)
            .await?
            .into_iter()
            .map(|(key, entity, _)| (key, entity))
            .collect();
        let mut changes = Vec::new();
        let puts = args
            .get("put")
            .and_then(Json::as_array)
            .cloned()
            .unwrap_or_default();
        for record in &puts {
            let key = record
                .get("id")
                .and_then(Json::as_str)
                .ok_or_else(|| anyhow!("each record needs a string id"))?;
            if !matches!(record["typeName"].as_str(), Some("shape" | "binding")) {
                bail!("{key}: only shape and binding records belong on a table");
            }
            let json = record.to_string();
            if json.len() > MAX_RECORD {
                bail!("{key}: record is larger than {MAX_RECORD} bytes");
            }
            let entity = match existing.get(key) {
                Some(entity) => entity.clone(),
                None => {
                    let entity = new_id();
                    changes.push(set(&entity, TYPE, Value::String("shape".into()))?);
                    changes.push(set(
                        &entity,
                        PARENT,
                        Value::Entity(crate::store::entity(id)?),
                    )?);
                    changes.push(set(&entity, SHAPE_KEY, Value::String(key.into()))?);
                    entity
                }
            };
            changes.push(set(&entity, SHAPE_RECORD, Value::String(json))?);
            changes.push(str_or_unset(&entity, TEXT, &record_text(record))?);
            match record["props"].get("target").and_then(Json::as_str) {
                Some(target) if !target.is_empty() => match self.exists(target).await {
                    Ok(_) => changes.push(set(
                        &entity,
                        SHAPE_TARGET,
                        Value::Entity(crate::store::entity(target)?),
                    )?),
                    Err(_) if !strict => changes.push(unset(&entity, SHAPE_TARGET)?),
                    Err(_) => bail!("{key}: no page or block {target} to show"),
                },
                _ => changes.push(unset(&entity, SHAPE_TARGET)?),
            }
        }
        let mut removed = 0;
        for key in args
            .get("remove")
            .and_then(Json::as_array)
            .into_iter()
            .flatten()
        {
            let Some(entity) = key.as_str().and_then(|k| existing.get(k)) else {
                continue;
            };
            for attr in self.store.attrs(entity).await?.keys() {
                changes.push(unset(entity, attr)?);
            }
            removed += 1;
        }
        if !changes.is_empty() {
            changes.extend(self.touch(id, now_ms()).await?);
        }
        // No undo coalescing: a merged step keeps only its first inverse,
        // which is right for retyping one block but not for edits that
        // touch different shapes.
        Ok(Plan::new(
            changes,
            json!({ "id": id, "put": puts.len(), "removed": removed }),
        ))
    }
}

impl App {
    /// Add notes and corpus cards described in plain terms; the server
    /// writes canvas records the table accepts.
    pub async fn plan_add_to_table(&self, id: &str, args: &Json) -> Result<Plan> {
        self.table_attrs(id).await?;
        let items = args
            .get("items")
            .and_then(Json::as_array)
            .filter(|items| !items.is_empty())
            .ok_or_else(|| {
                anyhow!("give items: a list of notes ({{text}}) or cards ({{target}})")
            })?;
        let mut placed: Vec<Json> = Vec::new();
        for (_, _, a) in self.table_shapes(id).await? {
            if let Some(record) = s(&a, SHAPE_RECORD).and_then(|r| serde_json::from_str(&r).ok()) {
                placed.push(record);
            }
        }
        let mut top = placed
            .iter()
            .filter_map(|r| r["index"].as_str())
            .max()
            .map(str::to_owned);
        let content: Vec<_> = placed.iter().filter_map(bounds).collect();
        let mut cursor = content.iter().map(|b| b.0).reduce(f64::min).unwrap_or(0.0);
        let row = content
            .iter()
            .map(|b| b.1 + b.3)
            .reduce(f64::max)
            .map_or(0.0, |bottom| bottom + 2.0 * GAP);
        let mut records = Vec::new();
        let mut ids = Vec::new();
        for (n, item) in items.iter().enumerate() {
            let what = format!("item {}", n + 1);
            let target = item.get("target").and_then(Json::as_str);
            let text = item.get("text").and_then(Json::as_str);
            let (w, h) = match (target, text) {
                (Some(_), _) => (CARD_W, CARD_H),
                (None, Some(_)) => (NOTE_SIZE, NOTE_SIZE),
                (None, None) => bail!("{what}: give text for a note or target for a card"),
            };
            let (x, y) = match (
                item.get("x").and_then(Json::as_f64),
                item.get("y").and_then(Json::as_f64),
                item.get("near").and_then(Json::as_str),
            ) {
                (Some(x), Some(y), _) => (x, y),
                (_, _, Some(near)) => {
                    let (nx, ny, nw, _) = placed
                        .iter()
                        .find(|r| r["id"] == near)
                        .and_then(bounds)
                        .ok_or_else(|| anyhow!("{what}: no shape {near} on this table"))?;
                    (nx + nw + GAP, ny)
                }
                _ => {
                    let at = (cursor, row);
                    cursor += w + GAP;
                    at
                }
            };
            let index = match &top {
                Some(index) => format!("{index}V"),
                None => "a1".to_owned(),
            };
            top = Some(index.clone());
            let key = format!("shape:{}", new_id());
            let props = if let Some(target) = target {
                json!({ "w": w, "h": h, "target": target })
            } else {
                let color = item.get("color").and_then(Json::as_str).unwrap_or("black");
                if !NOTE_COLORS.contains(&color) {
                    bail!("{what}: color must be one of {}", NOTE_COLORS.join(", "));
                }
                json!({
                    "align": "middle", "color": color, "font": "draw", "fontSizeAdjustment": 1,
                    "growY": 0, "labelColor": "black", "richText": rich_text(text.unwrap_or_default()),
                    "scale": 1, "size": "m", "textLastEditedBy": null, "url": "",
                    "verticalAlign": "middle",
                })
            };
            let record = json!({
                "id": key, "typeName": "shape", "type": if target.is_some() { "ref" } else { "note" },
                "parentId": "page:page", "index": index, "x": x, "y": y, "rotation": 0,
                "isLocked": false, "opacity": 1, "meta": {}, "props": props,
            });
            placed.push(record.clone());
            records.push(record);
            ids.push(key);
        }
        let mut plan = self
            .plan_table_records(id, &json!({ "put": records }), true)
            .await?;
        plan.result = json!({ "id": id, "ids": ids });
        Ok(plan)
    }
}
