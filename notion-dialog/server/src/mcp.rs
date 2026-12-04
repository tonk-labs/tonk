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
create_row and update_row with values keyed by property name.\n\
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
                Ok(result) => ok(
                    &id,
                    json!({
                        "content": [{ "type": "text", "text": serde_json::to_string_pretty(&result).unwrap_or_default() }],
                        "structuredContent": if result.is_object() { result.clone() } else { json!({ "result": result }) },
                        "isError": false
                    }),
                ),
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
