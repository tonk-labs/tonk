//! MCP over streamable HTTP (`POST /mcp`), stateless: every tool is a
//! command from [`crate::commands::catalog`], so MCP clients have every
//! operation the web UI has.

use serde_json::{Value as Json, json};

use crate::commands;
use crate::model::{App, name_values};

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
- For interactive HTML, insert a code block with language dialog-canvas and HTML/CSS/JS in text. \
Use dialog-canvas:<database-id> to bind a database, or append :create to enable row creation. \
Inside the frame dialog.watch(({rows,properties}) => ...) receives fresh query_database snapshots, \
with row.values keyed by property id. await dialog.createRow(title, values) creates a normal row. \
A page containing just this block expands the canvas. Use a self-contained document with inline assets.\n\
- For workspace styling, use <body class=\"nd-canvas\"> with native buttons and form fields. Use nd-primary for the main button, nd-toolbar for controls, nd-card for panels, nd-badge for tags and nd-muted for secondary text. Use var(--bg), var(--text), var(--border) and var(--accent) for custom layouts. The kit follows the workspace theme and sizes inline content automatically. A page whose main content is one canvas automatically fills the host pane, in any block order. Child-page links and blank paragraphs can accompany it. Use a native <dialog> with showModal() and close() for a workspace-wide backdrop. Use the host page title and sidebar for navigation.\n\
- For shared workflow logic, list_operations(database) gives descriptions and source. define_operation saves ordinary \
JavaScript (db,args) => result. db.rows has named values, db.query(name,args) calls another saved query, db.facts(id) \
reads scoped Dialog attributes and db.find(attribute,value) selects matching entities. Actions return db.update(id,values) \
or db.create(title,values). Use run_query, preview_action and run_action. Bind the same functions to HTML with language \
dialog-canvas:<database-id>:query=<name>:action=<name>. dialog.watch(callback) receives query results and \
dialog.act(name,args) invokes the action.\n\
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
pub async fn handle(app: &App, message: Json, can_write: bool) -> Option<Json> {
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
            if !can_write && !commands::is_read(name) {
                return Some(ok(
                    &id,
                    json!({
                        "content": [{ "type": "text", "text": format!("Error: {name} changes the workspace, and this agent has read-only access") }],
                        "isError": true
                    }),
                ));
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
