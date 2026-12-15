//! First-run content, written through the same commands an agent uses.

use anyhow::Result;
use serde_json::{Value as Json, json};

use crate::commands::run;
use crate::model::App;
use crate::schema::{WORKSPACE, WS_NAME};

const GETTING_STARTED: &str = r#"👋 Welcome! This workspace is stored in a **dialog** database: every block, page and property is a fact in a local repository.

## The basics
- [ ] Click anywhere and just start typing
- [ ] Hit `/` to see all the types of content you can add: headers, to-dos, toggles, code, callouts…
- [ ] Highlight any text and use the menu that pops up to **style** *your* ~~writing~~ `however` <span color="red">you</span> like
- [ ] See the `⋮⋮` to the left of this checkbox on hover? Click and drag to move this line
- [ ] Click the `+ New page` button at the bottom of your sidebar to add a new page
- [ ] Click `Connect an agent` in your sidebar to let an agent work in this workspace too

> [!toggle] This is a toggle block. Click the little triangle to see more useful tips!
    Markdown shortcuts work too: type `# ` for a heading, `- ` for a list, `[] ` for a to-do, `> ` for a quote.
    Press `Tab` to indent a block under the one above it, and `Shift+Tab` to pull it back out.
    `Cmd+K` (or `Ctrl+K`) opens search. `Cmd+Z` undoes the last change, even one an agent made.

<aside>🤖 Everything you can do here, an agent can do over MCP at `/mcp`. Changes it makes show up live.</aside>

## Working with databases
Databases hold pages with properties. Open the **Tasks** page in the sidebar to see a board and a table over the same rows.
"#;

pub async fn seed_if_empty(app: &App) -> Result<()> {
    let ws = app.attrs(WORKSPACE).await?;
    if ws.contains_key(WS_NAME) || !app.children(WORKSPACE).await?.is_empty() {
        return Ok(());
    }
    run(
        app,
        "update_workspace",
        json!({ "name": "My Workspace", "icon": "🏠" }),
    )
    .await?;
    let start = run(
        app,
        "create_page",
        json!({ "title": "Getting Started", "icon": "👋", "cover": "gradient_3", "content": GETTING_STARTED }),
    )
    .await?;
    let start_id = start["id"].as_str().unwrap_or_default().to_string();
    run(
        app,
        "update_page",
        json!({ "id": start_id, "favorite": true }),
    )
    .await?;

    let tasks = run(
        app,
        "create_database",
        json!({
            "title": "Tasks",
            "icon": "✅",
            "view": "board",
            "properties": [
                { "name": "Status", "type": "status" },
                { "name": "Priority", "type": "select", "options": [
                    { "name": "High", "color": "red" }, { "name": "Medium", "color": "yellow" }, { "name": "Low", "color": "gray" }
                ] },
                { "name": "Due", "type": "date" },
                { "name": "Tags", "type": "multi_select", "options": [
                    { "name": "Design", "color": "purple" }, { "name": "Engineering", "color": "blue" }, { "name": "Research", "color": "green" }
                ] },
                { "name": "Estimate", "type": "number" },
                { "name": "Done", "type": "checkbox" }
            ]
        }),
    )
    .await?;
    let db = tasks["id"].as_str().unwrap_or_default().to_string();
    run(
        app,
        "update_view",
        json!({ "id": tasks["view"], "name": "Board" }),
    )
    .await?;
    run(
        app,
        "add_view",
        json!({ "database": db, "type": "table", "name": "All tasks" }),
    )
    .await?;
    run(
        app,
        "add_view",
        json!({ "database": db, "type": "calendar", "name": "Calendar" }),
    )
    .await?;
    let rows: Vec<Json> = vec![
        json!({ "title": "Sketch the onboarding flow", "values": { "Status": "Done", "Priority": "High", "Due": "2026-12-01", "Tags": ["Design"], "Estimate": 3, "Done": true } }),
        json!({ "title": "Write the sync protocol notes", "values": { "Status": "In progress", "Priority": "Medium", "Due": "2026-12-08", "Tags": ["Engineering", "Research"], "Estimate": 5 } }),
        json!({ "title": "Interview five early users", "values": { "Status": "Not started", "Priority": "High", "Due": "2026-12-12", "Tags": ["Research"], "Estimate": 8 } }),
        json!({ "title": "Fix the flaky import test", "values": { "Status": "In progress", "Priority": "Low", "Due": "2026-12-05", "Tags": ["Engineering"], "Estimate": 1 } }),
        json!({ "title": "Plan the launch post", "values": { "Status": "Not started", "Priority": "Medium", "Due": "2026-12-18", "Tags": ["Design"], "Estimate": 2 } }),
    ];
    for row in rows {
        let mut args = row;
        args["database"] = json!(db);
        run(app, "create_row", args).await?;
    }

    let journal = run(
        app,
        "create_page",
        json!({ "title": "Reading List", "icon": "📚", "content": "Books and papers worth the time.\n" }),
    )
    .await?;
    let jid = journal["id"].as_str().unwrap_or_default().to_string();
    let reading = run(
        app,
        "create_database",
        json!({
            "parent": jid, "title": "Library", "inline": true, "view": "gallery",
            "properties": [
                { "name": "Author", "type": "text" },
                { "name": "Kind", "type": "select", "options": [{ "name": "Book", "color": "brown" }, { "name": "Paper", "color": "blue" }] },
                { "name": "Rating", "type": "number" },
                { "name": "Stars", "type": "formula", "formula": "if(empty(prop(\"Rating\")), \"\", concat(\"★\", format(prop(\"Rating\"))))" }
            ]
        }),
    )
    .await?;
    let rdb = reading["id"].as_str().unwrap_or_default().to_string();
    for (title, author, kind, rating, icon) in [
        (
            "Designing Data-Intensive Applications",
            "Martin Kleppmann",
            "Book",
            5,
            "📘",
        ),
        (
            "Local-first software",
            "Kleppmann, Wiggins, van Hardenberg, McGranaghan",
            "Paper",
            5,
            "📄",
        ),
        ("The Mythical Man-Month", "Fred Brooks", "Book", 4, "📗"),
    ] {
        run(
            app,
            "create_row",
            json!({ "database": rdb, "title": title, "icon": icon, "values": { "Author": author, "Kind": kind, "Rating": rating } }),
        )
        .await?;
    }
    app.clear_history().await;
    Ok(())
}
