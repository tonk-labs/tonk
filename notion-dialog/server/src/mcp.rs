//! MCP over streamable HTTP (`POST /mcp`), stateless: every tool is a
//! command from [`crate::commands::catalog`], so MCP clients have every
//! operation the web UI has.

use serde_json::{Value as Json, json};

use crate::commands;
use crate::model::App;

pub const INSTRUCTIONS: &str = "\
A Notion-style workspace of pages, blocks and databases, stored in a dialog-db repository. \
Every action in the web UI is one of these tools, and changes appear live in open browser tabs.\n\
\n\
- Orient with get_workspace (the page tree) or search. Ids are short strings like `k3j9x0a1b2c3`.\n\
- Read a page with get_page; format=markdown is the easiest to read, format=json gives block ids to edit.\n\
- Write page bodies as markdown with create_page(content), append_markdown or replace_page_content; \
edit single blocks with update_block, insert_blocks, move_blocks and delete_blocks.\n\
- Block text is inline markdown: **bold**, *italic*, ~~strike~~, `code`, [link](url), <u>underline</u>, \
<span color=\"red\">colored</span>, and page mentions [Title](page:<id>).\n\
- Databases: get_database for the schema, query_database for rows (filters/sorts by property name), \
create_row and update_row with values keyed by property name. Rows you read are keyed by property name too.\n\
- undo reverts the last change, whoever made it.";

pub fn tools() -> Json {
    let tools: Vec<Json> = commands::catalog()
        .into_iter()
        .map(|c| {
            json!({
                "name": c.name,
                "title": c.title,
                "description": c.description,
                "inputSchema": c.schema,
                "annotations": {
                    "title": c.title,
                    "readOnlyHint": c.read_only,
                    "destructiveHint": c.destructive,
                    "idempotentHint": c.read_only,
                    "openWorldHint": false
                }
            })
        })
        .collect();
    json!({ "tools": tools })
}

fn ok(id: &Json, result: Json) -> Json {
    json!({ "jsonrpc": "2.0", "id": id, "result": result })
}

fn err(id: &Json, code: i64, message: &str) -> Json {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
}

/// Answer one JSON-RPC message; `None` for a notification.
pub async fn handle(app: &App, message: Json) -> Option<Json> {
    let id = message.get("id").cloned();
    let method = message.get("method").and_then(Json::as_str).unwrap_or("");
    let params = message.get("params").cloned().unwrap_or(json!({}));
    let id = id?;
    Some(match method {
        "initialize" => {
            let version = params
                .get("protocolVersion")
                .and_then(Json::as_str)
                .unwrap_or("2025-06-18");
            ok(
                &id,
                json!({
                    "protocolVersion": version,
                    "capabilities": { "tools": { "listChanged": false } },
                    "serverInfo": { "name": "notion-dialog", "title": "Pages on dialog", "version": env!("CARGO_PKG_VERSION") },
                    "instructions": INSTRUCTIONS
                }),
            )
        }
        "ping" => ok(&id, json!({})),
        "tools/list" => ok(&id, tools()),
        "tools/call" => {
            let name = params.get("name").and_then(Json::as_str).unwrap_or("");
            let args = params.get("arguments").cloned().unwrap_or(json!({}));
            if !commands::catalog().iter().any(|c| c.name == name) {
                return Some(err(&id, -32602, &format!("unknown tool {name}")));
            }
            match crate::model::ORIGIN
                .scope("mcp".to_string(), commands::run(app, name, args))
                .await
            {
                Ok(mut result) => {
                    name_values(&mut result);
                    ok(
                        &id,
                        json!({
                            "content": [{ "type": "text", "text": serde_json::to_string_pretty(&result).unwrap_or_default() }],
                            "structuredContent": if result.is_object() { result.clone() } else { json!({ "result": result }) },
                            "isError": false
                        }),
                    )
                }
                Err(e) => ok(
                    &id,
                    json!({
                        "content": [{ "type": "text", "text": format!("Error: {e:#}") }],
                        "isError": true
                    }),
                ),
            }
        }
        "resources/list" => ok(&id, json!({ "resources": [] })),
        "prompts/list" => ok(&id, json!({ "prompts": [] })),
        _ => err(&id, -32601, &format!("method {method} not found")),
    })
}

/// Agents read row values by property name, the way they write them; the
/// interface keys them by property id. Rewrites `values` and `rows[].values`
/// of a result that lists its `properties`. A name two properties share keeps
/// the id, so no value is lost.
fn name_values(result: &mut Json) {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_keys_row_values_by_property_name() {
        let mut result = json!({
            "properties": [
                { "id": "p1", "name": "Status" },
                { "id": "p2", "name": "Tag" },
                { "id": "p3", "name": "Tag" }
            ],
            "rows": [{ "values": { "p1": "Done", "p2": "a", "p3": "b" } }],
            "values": { "p1": "Done" }
        });
        name_values(&mut result);
        assert_eq!(
            result["rows"][0]["values"],
            json!({ "Status": "Done", "p2": "a", "p3": "b" })
        );
        assert_eq!(result["values"], json!({ "Status": "Done" }));
    }
}
