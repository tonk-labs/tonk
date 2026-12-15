//! Handoffs: a section of a board shipped to an agent. The handoff is a
//! small fact on the board (who shipped which section, when, and the board's
//! version then); the agent reads the live board from it and returns to the
//! board when it is done.
use super::*;
use notion_board::{Item, Kind};
use std::collections::VecDeque;

/// How much of a card's page goes into a handoff.
const MAX_EXCERPT: usize = 6000;

const INSTRUCTIONS: &str = "A team shipped this handoff from a board. The spec section is what they decided: build what it describes and treat it as the source of truth. The context is the rest of the board, nearest the spec first; cards show workspace pages, and you can read any of them, or anything else in the workspace, with get_page and search. Work until you are done without checking back. When you finish, call submit_return with this handoff's id: a short summary, links to what you made, and only the things the team needs to act on.";

/// Items of the section `spec` (anywhere under it), and the rest of the
/// board ordered by how many parent and anchor links separate them from it.
fn split<'a>(items: &'a [Item], spec: &str) -> (Vec<&'a Item>, Vec<&'a Item>) {
    let mut links: HashMap<&str, Vec<&str>> = HashMap::new();
    for item in items {
        for other in [
            item.parent.as_deref(),
            item.anchor.as_ref().map(|a| a.to.as_str()),
        ]
        .into_iter()
        .flatten()
        {
            links.entry(item.id.as_str()).or_default().push(other);
            links.entry(other).or_default().push(item.id.as_str());
        }
    }
    let by_id: HashMap<&str, &Item> = items.iter().map(|i| (i.id.as_str(), i)).collect();
    let within = |item: &Item| {
        let mut parent = item.parent.as_deref();
        let mut guard = 0;
        while let Some(p) = parent {
            if p == spec {
                return true;
            }
            parent = by_id.get(p).and_then(|i| i.parent.as_deref());
            guard += 1;
            if guard > 32 {
                break;
            }
        }
        false
    };
    let mut distance: HashMap<&str, usize> = HashMap::from([(spec, 0)]);
    let mut queue = VecDeque::from([spec]);
    while let Some(at) = queue.pop_front() {
        let d = distance[at];
        for next in links.get(at).into_iter().flatten() {
            if !distance.contains_key(next) {
                distance.insert(next, d + 1);
                queue.push_back(next);
            }
        }
    }
    let mut inside: Vec<&Item> = items.iter().filter(|i| within(i)).collect();
    inside.sort_by(|a, b| a.order.total_cmp(&b.order));
    let mut outside: Vec<&Item> = items
        .iter()
        .filter(|i| i.id != spec && !within(i) && i.kind != Kind::Stamp)
        .collect();
    outside.sort_by_key(|i| {
        (
            distance.get(i.id.as_str()).copied().unwrap_or(usize::MAX),
            i.order as i64,
        )
    });
    (inside, outside)
}

/// The line a person pastes into their agent to start it on a handoff.
fn prompt(id: &str) -> String {
    format!(
        "Using this workspace's MCP tools, call get_handoff with id {id}, do the work it describes, and finish with submit_return."
    )
}

fn excerpt(text: &str) -> String {
    if text.len() <= MAX_EXCERPT {
        return text.to_string();
    }
    let mut end = MAX_EXCERPT;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}\n\n[... cut; get_page has the rest]", &text[..end])
}

impl App {
    /// The board's latest saved version, if it has one.
    async fn board_revision(&self, board: &str) -> Result<Option<String>> {
        let history = self.page_history(board, None, false).await?;
        Ok(history["versions"][0]["revision"]
            .as_str()
            .map(str::to_owned))
    }

    async fn handoff_attrs(&self, id: &str) -> Result<Attrs> {
        let attrs = self.store.attrs(id).await?;
        if s(&attrs, TYPE).as_deref() != Some("handoff") {
            bail!("no handoff with id {id}");
        }
        Ok(attrs)
    }

    async fn member_name(&self, id: Option<String>) -> Result<Json> {
        Ok(match id {
            Some(id) => match self.member(&id).await? {
                Some(m) => json!({ "id": id, "name": m.name }),
                None => json!({ "id": id }),
            },
            None => Json::Null,
        })
    }

    /// A handoff's own facts, for listings.
    async fn handoff_json(&self, id: &str, attrs: &Attrs) -> Result<Json> {
        Ok(json!({
            "id": id,
            "board": parent_of(attrs),
            "spec": s(attrs, HANDOFF_SPEC),
            "status": s(attrs, HANDOFF_STATUS),
            "note": s(attrs, HANDOFF_NOTE),
            "shipped_by": self.member_name(eref(attrs, HANDOFF_SHIPPED_BY)).await?,
            "shipped_at": int(attrs, HANDOFF_SHIPPED_AT),
            "returned_by": self.member_name(eref(attrs, HANDOFF_RETURNED_BY)).await?,
            "returned_at": int(attrs, HANDOFF_RETURNED_AT),
            "return_section": s(attrs, HANDOFF_RETURN),
            "prompt": prompt(id),
        }))
    }

    /// The handoffs shipped from a board, newest first.
    pub(crate) async fn board_handoffs(&self, board: &str) -> Result<Json> {
        let mut out = Vec::new();
        for (id, attrs) in self.children(board).await? {
            if s(&attrs, TYPE).as_deref() == Some("handoff") {
                out.push(self.handoff_json(&id, &attrs).await?);
            }
        }
        out.sort_by_key(|h| std::cmp::Reverse(h["shipped_at"].as_i64().unwrap_or(0)));
        Ok(json!(out))
    }

    /// Ship a section of a board: record who shipped it, when, and the
    /// board's version, and give back the line that points an agent at it.
    pub async fn plan_ship(&self, args: &Json) -> Result<Plan> {
        let board = args
            .get("board")
            .and_then(Json::as_str)
            .ok_or_else(|| anyhow!("missing string argument `board`"))?;
        let spec = args
            .get("spec")
            .and_then(Json::as_str)
            .ok_or_else(|| anyhow!("missing string argument `spec`: the section to ship"))?;
        let board_json = self.get_board(board).await?;
        let items: Vec<Item> = serde_json::from_value(board_json["items"].clone())?;
        let Some(section) = items.iter().find(|i| i.id == spec) else {
            bail!("no item {spec} on board {board}");
        };
        if section.kind != Kind::Section {
            bail!("the spec must be a section; {spec} is a {:?}", section.kind);
        }
        if split(&items, spec).0.is_empty() {
            bail!("the spec section is empty; put the spec in it before shipping");
        }
        let id = new_id();
        let now = now_ms();
        let author = author();
        let mut changes = vec![
            set(&id, TYPE, Value::String("handoff".into()))?,
            set(&id, PARENT, Value::Entity(crate::store::entity(board)?))?,
            set(&id, HANDOFF_SPEC, Value::String(spec.into()))?,
            set(&id, HANDOFF_STATUS, Value::String("shipped".into()))?,
            set(&id, HANDOFF_SHIPPED_AT, Value::SignedInt(now))?,
        ];
        if !author.is_empty() {
            changes.push(set(
                &id,
                HANDOFF_SHIPPED_BY,
                Value::Entity(crate::store::entity(&author)?),
            )?);
        }
        if let Some(revision) = self.board_revision(board).await? {
            changes.push(set(&id, HANDOFF_REVISION, Value::String(revision))?);
        }
        if let Some(note) = args
            .get("note")
            .and_then(Json::as_str)
            .filter(|n| !n.trim().is_empty())
        {
            changes.push(set(&id, HANDOFF_NOTE, Value::String(note.into()))?);
        }
        changes.extend(self.touch(board, now).await?);
        Ok(Plan::new(
            changes,
            json!({ "id": id, "board": board, "prompt": prompt(&id) }),
        ))
    }

    /// Resolve a card's target to what an agent needs to read it.
    async fn card_json(&self, target: &str) -> Result<Json> {
        let page = match self.get_page(target, true).await {
            Ok(page) => page,
            Err(_) => return Ok(json!({ "id": target, "missing": true })),
        };
        let mut out = json!({
            "id": target,
            "type": page["type"],
            "title": page["title"],
            "breadcrumbs": page["breadcrumbs"],
        });
        if let Some(blocks) = page.get("blocks").and_then(Json::as_array)
            && !blocks.is_empty()
        {
            out["markdown"] = json!(excerpt(&crate::markdown::export(blocks)));
        }
        for key in ["properties", "values"] {
            if let Some(v) = page.get(key) {
                out[key] = v.clone();
            }
        }
        Ok(out)
    }

    async fn item_json(&self, item: &Item, with_html: bool) -> Result<Json> {
        let mut out = json!({ "id": item.id, "kind": item.kind });
        if let Some(text) = &item.text {
            out["text"] = json!(text);
        }
        if let Some(parent) = &item.parent {
            out["section"] = json!(parent);
        }
        if let Some(target) = &item.target {
            out["card"] = self.card_json(target).await?;
        }
        if let Some(html) = &item.html {
            if with_html {
                out["html"] = json!(html);
            } else {
                out["has_html"] = json!(true);
            }
        }
        Ok(out)
    }

    /// What an agent works from: the spec section first, with its cards
    /// resolved, then the rest of the board nearest the spec first.
    pub async fn get_handoff(&self, id: &str) -> Result<Json> {
        let attrs = self.handoff_attrs(id).await?;
        let board = parent_of(&attrs).ok_or_else(|| anyhow!("handoff {id} has no board"))?;
        let spec = s(&attrs, HANDOFF_SPEC).unwrap_or_default();
        let board_json = self.get_board(&board).await?;
        let items: Vec<Item> = serde_json::from_value(board_json["items"].clone())?;
        let section = items.iter().find(|i| i.id == spec);
        let (inside, outside) = split(&items, &spec);
        let mut spec_items = Vec::new();
        for item in inside {
            spec_items.push(self.item_json(item, true).await?);
        }
        let mut context = Vec::new();
        for item in outside {
            context.push(self.item_json(item, false).await?);
        }
        let shipped = s(&attrs, HANDOFF_REVISION);
        let now = self.board_revision(&board).await?;
        let mut handoff = self.handoff_json(id, &attrs).await?;
        if let Some(obj) = handoff.as_object_mut() {
            obj.remove("board");
        }
        Ok(json!({
            "handoff": handoff,
            "instructions": INSTRUCTIONS,
            "board": { "id": board, "title": board_json["title"] },
            "changed_since_ship": shipped.is_some() && shipped != now,
            "spec": {
                "id": spec,
                "title": section.and_then(|s| s.text.clone()),
                "missing": section.is_none(),
                "items": spec_items,
            },
            "context": context,
        }))
    }

    /// The agent's return: a section beside the spec with its summary,
    /// what it made, and what the team needs to act on.
    pub async fn plan_submit_return(&self, id: &str, args: &Json) -> Result<Plan> {
        let attrs = self.handoff_attrs(id).await?;
        if s(&attrs, HANDOFF_STATUS).as_deref() != Some("shipped") {
            bail!("handoff {id} is not waiting for a return");
        }
        let board = parent_of(&attrs).ok_or_else(|| anyhow!("handoff {id} has no board"))?;
        let spec = s(&attrs, HANDOFF_SPEC).unwrap_or_default();
        let summary = args
            .get("summary")
            .and_then(Json::as_str)
            .filter(|t| !t.trim().is_empty())
            .ok_or_else(|| anyhow!("missing string argument `summary`"))?;
        let strings = |key: &str| -> Vec<String> {
            args.get(key)
                .and_then(Json::as_array)
                .into_iter()
                .flatten()
                .filter_map(Json::as_str)
                .filter(|t| !t.trim().is_empty())
                .map(str::to_owned)
                .collect()
        };
        let needs = strings("needs_team");
        let links = strings("links");
        let section_id = format!("return-{id}");
        let mut children = vec![
            json!({ "id": format!("{section_id}-summary"), "text": summary, "color": "green" }),
        ];
        let mut last = format!("{section_id}-summary");
        if !links.is_empty() {
            let text = links
                .iter()
                .map(|l| format!("- {l}"))
                .collect::<Vec<_>>()
                .join("\n");
            let item = format!("{section_id}-links");
            children.push(json!({ "id": item, "text": format!("**Made**\n{text}"), "color": "blue", "below": last }));
            last = item;
        }
        for (n, need) in needs.iter().enumerate() {
            let item = format!("{section_id}-need-{n}");
            children.push(json!({ "id": item, "text": need, "color": "pink", "below": last }));
            last = item;
        }
        let returner = author();
        let name = match self.member(&returner).await? {
            Some(m) => m.name,
            None => "the agent".into(),
        };
        let mut section = json!({ "id": section_id, "section": format!("Return from {name}"), "items": children });
        let items: Vec<Item> =
            serde_json::from_value(self.get_board(&board).await?["items"].clone())?;
        if items.iter().any(|i| i.id == spec) {
            section["right_of"] = json!(spec);
        }
        let mut plan = self
            .plan_add_to_board(&board, &json!({ "items": [section] }))
            .await?;
        let now = now_ms();
        plan.changes
            .push(set(id, HANDOFF_STATUS, Value::String("returned".into()))?);
        plan.changes
            .push(set(id, HANDOFF_RETURNED_AT, Value::SignedInt(now))?);
        plan.changes
            .push(set(id, HANDOFF_RETURN, Value::String(section_id.clone()))?);
        if !returner.is_empty() {
            plan.changes.push(set(
                id,
                HANDOFF_RETURNED_BY,
                Value::Entity(crate::store::entity(&returner)?),
            )?);
        }
        plan.result = json!({ "id": id, "board": board, "return_section": section_id, "needs_team": needs.len() });
        Ok(plan)
    }

    /// The team has acted on a return.
    pub async fn plan_close_handoff(&self, id: &str) -> Result<Plan> {
        let attrs = self.handoff_attrs(id).await?;
        if s(&attrs, HANDOFF_STATUS).as_deref() == Some("closed") {
            bail!("handoff {id} is already closed");
        }
        Ok(Plan::new(
            vec![set(id, HANDOFF_STATUS, Value::String("closed".into()))?],
            json!({ "id": id }),
        ))
    }
}
