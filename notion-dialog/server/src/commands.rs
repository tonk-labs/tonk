//! The one command set. The web UI calls these over `POST /api/<name>`
//! and MCP clients call the same commands as tools, so anything the UI
//! does an agent can do.

use anyhow::{Result, anyhow, bail};
use serde_json::{Value as Json, json};

use crate::markdown;
use crate::model::{App, BlockSpec, Plan};
use crate::schema::{BLOCK_TYPES, COLORS, PROPERTY_TYPES, VIEW_TYPES, WORKSPACE};

pub struct Command {
    pub name: &'static str,
    pub title: &'static str,
    pub description: String,
    pub schema: Json,
    pub read_only: bool,
    pub destructive: bool,
}

fn obj(props: Json, required: &[&str]) -> Json {
    json!({ "type": "object", "properties": props, "required": required, "additionalProperties": false })
}

fn block_spec_schema() -> Json {
    json!({
        "type": "object",
        "description": "A block to insert. `children` nest under it (list items, toggle contents, sub-bullets).",
        "properties": {
            "id": { "type": "string", "description": "Optional id to give the block (a-z, 0-9, -, _); generated when omitted." },
            "type": { "type": "string", "enum": BLOCK_TYPES.iter().filter(|t| **t != "database").collect::<Vec<_>>() },
            "text": { "type": "string", "description": "Inline markdown: **bold**, *italic*, ~~strike~~, `code`, [link](url), <u>underline</u>, <span color=\"red\">color</span>, page mention [Title](page:<id>). For a page block this is its title." },
            "checked": { "type": "boolean", "description": "to_do only." },
            "language": { "type": "string", "description": "code only, e.g. rust, javascript, python." },
            "icon": { "type": "string", "description": "Emoji: callout icon, or a page's icon." },
            "url": { "type": "string", "description": "image or bookmark URL." },
            "caption": { "type": "string", "description": "image caption." },
            "cells": { "type": "array", "items": { "type": "string" }, "description": "table_row only: its cells as inline markdown. A table's children are its table_row blocks; the first is the header." },
            "color": { "type": "string", "enum": block_colors() },
            "children": { "type": "array", "items": { "type": "object" } }
        },
        "required": ["type"]
    })
}

fn block_colors() -> Vec<String> {
    let mut out: Vec<String> = COLORS.iter().map(|c| c.to_string()).collect();
    out.extend(COLORS[1..].iter().map(|c| format!("{c}_background")));
    out
}

fn filter_schema() -> Json {
    json!({
        "type": "array",
        "description": "Filters: [{property, op, value}]. property is a name or id. ops: equals, not_equals, contains, not_contains, starts_with, ends_with, gt, gte, lt, lte, before, after, on_or_before, on_or_after, is_empty, is_not_empty. Dates take YYYY-MM-DD or today/tomorrow/yesterday/one_week_ago/one_week_from_now. A list value for select/status means 'is any of'.",
        "items": { "type": "object", "properties": {
            "property": { "type": "string" }, "op": { "type": "string" }, "value": {}
        }, "required": ["property", "op"] }
    })
}

fn sort_schema() -> Json {
    json!({
        "type": "array",
        "description": "Sorts, first is primary: [{property, direction: asc|desc}].",
        "items": { "type": "object", "properties": {
            "property": { "type": "string" }, "direction": { "type": "string", "enum": ["asc", "desc"] }
        }, "required": ["property"] }
    })
}

fn property_spec_schema() -> Json {
    json!({
        "type": "object",
        "properties": {
            "name": { "type": "string" },
            "type": { "type": "string", "enum": PROPERTY_TYPES },
            "options": { "type": "array", "description": "select, multi_select, status: [{name, color, group?}] or plain names. Status groups: todo, in_progress, complete.", "items": {} },
            "format": { "type": "string", "description": "number only: number, number_with_commas, percent, dollar, euro, pound, yen." },
            "formula": { "type": "string", "description": "formula only, e.g. prop(\"Price\") * prop(\"Qty\"). Functions: if, concat, length, lower, upper, contains, replace, round, floor, ceil, abs, min, max, sum, sqrt, pow, empty, format, toNumber, now, today, dateBetween(a, b, unit), year, month, day." },
            "relation": { "type": "string", "description": "relation only: id of the database whose rows this links to." }
        },
        "required": ["type"]
    })
}

fn view_config_schema() -> Json {
    json!({
        "type": "object",
        "description": "View settings, merged into the current ones (null removes a key): filters, filter_mode (and|or), sorts, group_by (property id: board), date_property (property id: calendar), hidden (property ids not shown), order (property ids in column order), widths ({property id: px}), wrap (bool), card_preview (none|cover|content: gallery), card_size (small|medium|large), show_empty_groups (bool), group_order (option names).",
        "properties": {
            "filters": filter_schema(),
            "filter_mode": { "type": "string", "enum": ["and", "or"] },
            "sorts": sort_schema(),
            "group_by": { "type": ["string", "null"] },
            "date_property": { "type": ["string", "null"] },
            "hidden": { "type": "array", "items": { "type": "string" } },
            "order": { "type": "array", "items": { "type": "string" } },
            "widths": { "type": "object" },
            "wrap": { "type": "boolean" },
            "card_preview": { "type": "string", "enum": ["none", "cover", "content"] },
            "card_size": { "type": "string", "enum": ["small", "medium", "large"] },
            "show_empty_groups": { "type": "boolean" },
            "group_order": { "type": "array", "items": { "type": "string" } }
        }
    })
}

pub fn catalog() -> Vec<Command> {
    let id = |what: &str| json!({ "type": "string", "description": what });
    let where_ = |props: &mut Json| {
        props["after"] = json!({ "type": "string", "description": "Place after this sibling id. Default: at the end." });
        props["before"] =
            json!({ "type": "string", "description": "Place before this sibling id." });
    };
    let mut create_page = json!({
        "parent": id("Page (or block) to create it in; omit for the top of the workspace."),
        "title": { "type": "string" },
        "icon": { "type": "string", "description": "An emoji." },
        "cover": { "type": "string", "description": "Image URL, or a gradient name: gradient_1..gradient_8, solid_red, solid_yellow, solid_blue, solid_beige." },
        "content": { "type": "string", "description": "Page body as markdown (see get_page format=markdown for the dialect)." },
        "blocks": { "type": "array", "items": block_spec_schema(), "description": "Page body as structured blocks, instead of content." },
        "layout": { "type": "string", "enum": ["board"], "description": "board makes a board instead of a document: notes, text, cards of corpus items, stamps, sections and HTML mocks, placed relative to each other (see add_to_board)." },
        "id": id("Optional id for the new page.")
    });
    where_(&mut create_page);
    let mut insert = json!({
        "parent": id("Page or block to insert into. A block's children render nested (inside a toggle, under a list item)."),
        "blocks": { "type": "array", "items": block_spec_schema() }
    });
    where_(&mut insert);
    let mut append = json!({
        "parent": id("Page or block to append to."),
        "markdown": { "type": "string" }
    });
    where_(&mut append);
    let mut move_ = json!({
        "ids": { "type": "array", "items": { "type": "string" }, "description": "Blocks or pages to move, in order." },
        "parent": id("New parent: a page, a block, a database (for pages becoming rows), or \"workspace\" for the top level.")
    });
    where_(&mut move_);
    let mut create_db = json!({
        "parent": id("Page to create it in; omit for the top of the workspace."),
        "title": { "type": "string" },
        "icon": { "type": "string" },
        "inline": { "type": "boolean", "description": "Show the database inside the parent page's content (true) or as its own page (false, default)." },
        "properties": { "type": "array", "items": property_spec_schema(), "description": "Properties besides the title (called Name unless a {type: title, name} entry renames it)." },
        "view": { "type": "string", "enum": VIEW_TYPES, "description": "First view. Default table." },
        "id": id("Optional id for the database.")
    });
    where_(&mut create_db);
    let mut create_row = json!({
        "database": id("Database id."),
        "title": { "type": "string" },
        "icon": { "type": "string" },
        "values": { "type": "object", "description": "Property values keyed by property name or id. text: string; number: number; select/status: option name (new select options are added); multi_select: list of names; date: \"YYYY-MM-DD\" or {start, end}; checkbox: bool; url/email/phone: string; relation: list of row ids." },
        "content": { "type": "string", "description": "Row page body as markdown." },
        "id": id("Optional id for the row.")
    });
    where_(&mut create_row);

    let page_fields = json!({
        "id": id("Page or database id."),
        "title": { "type": "string" },
        "base": { "type": "string", "description": "The version `title` was typed against: `heads` from get_page, or from an earlier answer. Others' renames since are kept; the answer carries the merged title as `text`, `heads` and `merged_heads`, as update_block's do." },
        "icon": { "type": ["string", "null"], "description": "Emoji, or null to remove." },
        "cover": { "type": ["string", "null"], "description": "Image URL or gradient name, or null to remove." },
        "cover_position": { "type": "number", "description": "Vertical focus of the cover, 0-100." },
        "full_width": { "type": "boolean" },
        "small_text": { "type": "boolean" },
        "font": { "type": "string", "enum": ["default", "serif", "mono"] },
        "favorite": { "type": "boolean" },
        "locked": { "type": "boolean" },
        "inline": { "type": "boolean", "description": "Databases only." }
    });

    let invocation = obj(
        json!({"database": id("Database id"), "name": id("Stored operation name"), "args": {"type":"object"}}),
        &["database", "name"],
    );
    let cmds = vec![
        ("define_operation", "Define a workspace operation", "Save or replace a named synchronous JavaScript function (db, args) => result on this database. db.rows contains all live rows with values keyed by property name; db.facts(row.id) reads raw Dialog attributes. Queries return JSON. Actions must return db.update(id, values) or db.create(title, values); throw Error to reject.".into(), obj(json!({"database":id("Database id"),"name":id("Lowercase letters, digits, underscores"),"kind":{"enum":["query","action"],"type":"string"},"description":id("Purpose and expected arguments"),"source":id("JavaScript function expression")}), &["database","name","kind","description","source"]), false,false),
        ("list_operations","List workspace operations","Inspect names, descriptions and JavaScript source for this database.".into(),obj(json!({"database":id("Database id")}), &["database"]),true,false),
        ("run_query","Run a named query","Evaluate the stored database query and return its JSON result under value.".into(),invocation.clone(),true,false),
        ("preview_action","Preview a named action","Evaluate the stored action and validate the proposed row change without saving.".into(),invocation.clone(),true,false),
        ("run_action","Run a named action","Re-evaluate the action against current data and commit its validated row change.".into(),invocation,false,false),
        ("get_workspace", "Get workspace", "The sidebar: workspace name, favorites, and every page and database as a nested tree (database rows are left out). Start here to find page ids.".to_string(), obj(json!({}), &[]), true, false),
        ("get_page", "Get page", "A page with its content. format=json gives the block tree (ids, types, inline-markdown text, children); format=markdown gives the body as markdown. Also returns breadcrumbs, cover, icon, layout flags, comments, backlinks, and, for a database row, its properties and values.".into(),
            obj(json!({ "id": id("Page id."), "format": { "type": "string", "enum": ["json", "markdown"], "default": "json" } }), &["id"]), true, false),
        ("page_history", "Page version history", "List saved versions of a page title and body, newest first, with recorded page edit times in Unix milliseconds. Supply a revision from this list to read its Markdown.".into(),
            obj(json!({ "id": id("Page id."), "revision": { "type": "string", "description": "Revision returned for this page." }, "format": { "type":"string", "enum":["markdown","blocks"], "default":"markdown" } }), &["id"]), true, false),
        ("restore_page_version", "Restore page version", "Restore an earlier page title and content blocks as one undoable edit. Child pages and databases keep their own content. Pass the latest revision you saw to protect against intervening edits.".into(),
            obj(json!({ "id": id("Page id."), "revision": id("Content revision to restore."), "expected_revision": id("Current page content revision returned by page_history.") }), &["id","revision","expected_revision"]), false, false),
        ("get_block", "Get block", "One block with its nested children, and the page containing it.".into(), obj(json!({ "id": id("Block id.") }), &["id"]), true, false),
        ("search", "Search", "Find pages whose title or content contains the query (case-insensitive). Use page_root to search only that page and its descendants. An empty query lists recently edited pages within the scope.".into(),
            obj(json!({ "query": { "type": "string" }, "limit": { "type": "integer", "default": 20 }, "page_root": id("Optional root page or database id. Omit to search the whole workspace.") }), &["query"]), true, false),
        ("search_passages", "Search passages", "Search visible block text and attached comments under a page or database. Give up to four short keyword queries, one per topic. Returns up to four ranked, quoted passages per query with page, block and optional comment IDs; read get_page for surrounding context.".into(),
            obj(json!({ "page_root": id("Root page or database"), "queries": {"type":"array","minItems":1,"maxItems":4,"items":{"type":"string","maxLength":256}} }), &["page_root","queries"]), true, false),
        ("related_passages", "Related passages", "Find visible passages on other pages that mention the same page or share terms with draft text.".into(),
            obj(json!({ "id": id("Current page id."), "text": { "type": "string", "description": "Draft passage in inline markdown." }, "semantic": { "type": "boolean", "description": "Include local embedding matches when the server has a model configured." } }), &["id", "text"]), true, false),
        ("list_trash", "List trash", "Pages and databases in the trash.".into(), obj(json!({}), &[]), true, false),
        ("get_database", "Get database", "A database's schema: properties (with ids, types, options) and views (with filters, sorts, grouping).".into(), obj(json!({ "id": id("Database id.") }), &["id"]), true, false),
        ("query_database", "Query database", "Rows of a database with all property values, filtered and sorted by a view (default: the first view) or by filters and sorts given here, which replace the view's.".into(),
            obj(json!({ "id": id("Database id."), "view": id("View id or name."), "filters": filter_schema(), "filter_mode": { "type": "string", "enum": ["and", "or"] }, "sorts": sort_schema(), "search": { "type": "string", "description": "Only rows whose values contain this text." } }), &["id"]), true, false),
        ("list_members", "List members", "The people and agents in this workspace: name, kind (person or agent), who connected an agent (owner), the key each writes with, and when they joined or were removed. page_history names the member behind each version.".into(), obj(json!({}), &[]), true, false),
        ("list_comments", "List comments", "Comments on a page and on its blocks.".into(), obj(json!({ "page": id("Page id.") }), &["page"]), true, false),

        ("create_page", "Create page", "Create a page, optionally with a body given as markdown (content) or blocks. A page inside another page also appears as a block in its content and under it in the sidebar.".into(), obj(create_page, &[]), false, false),
        ("update_page", "Update page", "Change a page's or database's title, icon, cover, layout (full_width, small_text, font), favorite or locked state. Only the fields given change.".into(), obj(page_fields, &["id"]), false, false),
        ("insert_blocks", "Insert blocks", "Insert blocks into a page or under a block.".into(), obj(insert, &["parent", "blocks"]), false, false),
        ("append_markdown", "Append markdown", "Parse markdown into blocks and insert them into a page or block (at the end unless after/before is given).".into(), obj(append, &["parent", "markdown"]), false, false),
        ("replace_page_content", "Replace page content", "Replace every content block of a page with the markdown given. Child pages and databases in the page are kept.".into(),
            obj(json!({ "id": id("Page id."), "markdown": { "type": "string" } }), &["id", "markdown"]), false, true),
        ("update_block", "Update block", "Change a block's text, type (turn into), checked state, language, icon, url, caption or color, or a table_row's cells. Only the fields given change.".into(),
            obj(json!({
                "id": id("Block id."),
                "type": { "type": "string", "enum": BLOCK_TYPES.iter().filter(|t| **t != "database").collect::<Vec<_>>() },
                "text": { "type": "string", "description": "Inline markdown." },
                "base": { "type": "string", "description": "The version `text` was typed against: `heads` from get_page, or from an earlier update_block answer; \"\" for a block get_page gave no heads. Others' edits since are kept. The answer carries the merged `text`, `heads` (the version of the text sent) and `merged_heads` (the version of the merged text): send `merged_heads` next if you show the merged text, `heads` if you do not. Without base, `text` replaces what is there." },
                "join": { "type": "object", "properties": { "id": { "type": "string" }, "text": { "type": "string" } }, "required": ["id", "text"], "description": "When `text` ends with another block's text because that block is being joined onto this one (and deleted after): its id, and its text as it was read. If others typed in it since, `text` gets what it holds now and the answer carries the merged `text`." },
                "checked": { "type": "boolean" },
                "language": { "type": "string" },
                "icon": { "type": ["string", "null"] },
                "url": { "type": ["string", "null"] },
                "caption": { "type": ["string", "null"] },
                "cells": { "type": "array", "items": { "type": "string" }, "description": "table_row only: its cells as inline markdown." },
                "color": { "type": ["string", "null"], "description": "default, gray, brown, orange, yellow, green, blue, purple, pink, red, or any of those with _background" }
            }), &["id"]), false, false),
        ("move_blocks", "Move blocks", "Move blocks or pages to a new parent and position: reorder, indent (move under the previous sibling), outdent, or move a page to another page.".into(), obj(move_, &["ids", "parent"]), false, false),
        ("delete_blocks", "Delete blocks", "Delete content blocks and everything nested in them. Use trash_page for pages so they can be restored.".into(),
            obj(json!({ "ids": { "type": "array", "items": { "type": "string" } } }), &["ids"]), false, true),
        ("duplicate", "Duplicate", "Copy a block, page or database (with its content, properties, views and rows) right after the original.".into(), obj(json!({ "id": id("Block, page or database id.") }), &["id"]), false, false),
        ("trash_page", "Move to trash", "Move a page or database to the trash. Its sub-pages go with it.".into(), obj(json!({ "id": id("Page or database id.") }), &["id"]), false, false),
        ("restore_page", "Restore from trash", "Bring a page back from the trash, to its old place or the top of the workspace.".into(), obj(json!({ "id": id("Page id.") }), &["id"]), false, false),
        ("delete_forever", "Delete forever", "Permanently delete a page that is in the trash, and everything in it.".into(), obj(json!({ "id": id("Page id.") }), &["id"]), false, true),

        ("create_database", "Create database", "Create a database (a collection of pages with properties) as its own page or inline in a page.".into(), obj(create_db, &[]), false, false),
        ("add_property", "Add property", "Add a property (column) to a database.".into(), {
            let mut p = property_spec_schema();
            p["properties"]["database"] = id("Database id.");
            p["properties"]["after"] = id("Property id to place it after.");
            p["required"] = json!(["database", "type"]);
            p
        }, false, false),
        ("update_property", "Update property", "Rename a property, change its type (values are converted), replace its options (an option with `previous` renames that option in every row), or move it after another property.".into(), {
            let mut p = property_spec_schema();
            p["properties"]["database"] = id("Database id.");
            p["properties"]["property"] = id("Property id or name.");
            p["properties"]["after"] = json!({ "type": ["string", "null"], "description": "Property id to move it after; null moves it first." });
            p["required"] = json!(["database", "property"]);
            p
        }, false, false),
        ("delete_property", "Delete property", "Delete a property and its values from every row.".into(),
            obj(json!({ "database": id("Database id."), "property": id("Property id or name.") }), &["database", "property"]), false, true),
        ("create_row", "Create row", "Add a row (a page) to a database with property values.".into(), obj(create_row, &["database"]), false, false),
        ("update_row", "Update row", "Set property values on a database row. Keys are property names or ids; null clears a value.".into(),
            obj(json!({ "id": id("Row id."), "values": { "type": "object" } }), &["id", "values"]), false, false),
        ("add_view", "Add view", "Add a view (table, board, list, gallery, calendar) to a database.".into(),
            obj(json!({ "database": id("Database id."), "type": { "type": "string", "enum": VIEW_TYPES }, "name": { "type": "string" }, "config": view_config_schema() }), &["database", "type"]), false, false),
        ("update_view", "Update view", "Rename a view, change its type, or change its filters, sorts, grouping, hidden properties and layout.".into(),
            obj(json!({ "id": id("View id."), "name": { "type": "string" }, "type": { "type": "string", "enum": VIEW_TYPES }, "config": view_config_schema() }), &["id"]), false, false),
        ("delete_view", "Delete view", "Delete a view. A database keeps at least one.".into(), obj(json!({ "id": id("View id.") }), &["id"]), false, true),

        ("add_comment", "Add comment", "Comment on a page or a block.".into(), obj(json!({ "target": id("Page or block id."), "text": { "type": "string" } }), &["target", "text"]), false, false),
        ("update_comment", "Update comment", "Edit, resolve or delete a comment.".into(),
            obj(json!({ "id": id("Comment id."), "text": { "type": "string" }, "resolved": { "type": "boolean" }, "delete": { "type": "boolean" } }), &["id"]), false, false),
        ("update_workspace", "Update workspace", "Rename the workspace or change its icon.".into(),
            obj(json!({ "name": { "type": "string" }, "icon": { "type": ["string", "null"] } }), &[]), false, false),
        ("undo", "Undo", "Undo the last change (from the UI or an agent).".into(), obj(json!({}), &[]), false, false),
        ("redo", "Redo", "Redo the last undone change.".into(), obj(json!({}), &[]), false, false),
        ("batch", "Batch", "Run several write commands in order as one undo step: [{command, args}]. Each sees the writes of the ones before it.".into(),
            obj(json!({ "commands": { "type": "array", "items": { "type": "object", "properties": { "command": { "type": "string" }, "args": { "type": "object" } }, "required": ["command"] } } }), &["commands"]), false, false),
        ("ship", "Ship", "Ship a section of a board to an agent as its spec. Records who shipped it, when and the board's version, and returns a handoff id and a line to paste into the agent. The board stays live: the agent reads it through get_handoff.".into(),
            obj(json!({ "board": id("Board id."), "spec": id("Id of the section on the board that holds the spec."), "note": { "type": "string", "description": "Optional message to the agent." } }), &["board", "spec"]), false, false),
        ("get_handoff", "Get handoff", "What a shipped handoff asks for: instructions, the spec section's items with cards resolved to the pages they show (title, markdown, properties) and mocks' HTML, then the rest of the board nearest the spec first. changed_since_ship says whether the board has moved on since.".into(),
            obj(json!({ "id": id("Handoff id.") }), &["id"]), true, false),
        ("submit_return", "Submit return", "Return to the board when the work is done: a section beside the spec with a short summary, what you made (links: pull requests, pages, previews), and only what the team needs to act on (needs_team; none if nothing does). Marks the handoff returned.".into(),
            obj(json!({ "id": id("Handoff id."), "summary": { "type": "string", "description": "What you did, in a few lines of inline markdown." }, "links": { "type": "array", "items": { "type": "string" }, "description": "Markdown links to what you made." }, "needs_team": { "type": "array", "items": { "type": "string" }, "description": "Each thing the team needs to decide or do; leave out anything that does not need them." } }), &["id", "summary"]), false, false),
        ("close_handoff", "Close handoff", "Mark a returned handoff closed once the team has acted on it.".into(),
            obj(json!({ "id": id("Handoff id.") }), &["id"]), false, false),
    ];
    let board = notion_board::commands()
        .into_iter()
        .map(|(name, description, mut schema)| {
            schema["properties"]["id"] = id("Board id.");
            let mut required = vec![json!("id")];
            required.extend(schema["required"].as_array().cloned().unwrap_or_default());
            schema["required"] = json!(required);
            let (title, read_only) = match name {
                "get_board" => ("Get board", true),
                "add_to_board" => ("Add to board", false),
                _ => ("Update board", false),
            };
            (
                name,
                title,
                description.to_string(),
                schema,
                read_only,
                false,
            )
        });
    cmds.into_iter()
        .chain(board)
        .map(
            |(name, title, description, schema, read_only, destructive)| Command {
                name,
                title,
                description,
                schema,
                read_only,
                destructive,
            },
        )
        .collect()
}

fn str_arg<'a>(args: &'a Json, key: &str) -> Result<&'a str> {
    args.get(key)
        .and_then(Json::as_str)
        .ok_or_else(|| anyhow!("missing string argument `{key}`"))
}

fn opt<'a>(args: &'a Json, key: &str) -> Option<&'a str> {
    args.get(key).and_then(Json::as_str)
}

fn ids_arg(args: &Json) -> Result<Vec<String>> {
    match args.get("ids") {
        Some(Json::Array(a)) => Ok(a
            .iter()
            .filter_map(|v| v.as_str().map(str::to_owned))
            .collect()),
        Some(Json::String(s)) => Ok(vec![s.clone()]),
        _ => bail!("missing argument `ids` (a list of ids)"),
    }
}

/// Run `name`. Reads answer directly; writes commit to dialog.
pub async fn run(app: &App, name: &str, args: Json) -> Result<Json> {
    let args = if args.is_null() { json!({}) } else { args };
    // Cover the entire read, guard evaluation and commit, including ordinary row writes.
    let _write = if !is_read(name) {
        let gate = app.command_gate.write().await;
        // Text edits a failed write left behind are no one's to undo.
        app.store.take_steps().await;
        Some(gate)
    } else {
        None
    };
    let _read = if matches!(name, "run_query" | "preview_action") {
        Some(app.command_gate.read().await)
    } else {
        None
    };
    match name {
        "list_operations" => crate::workflow::list(app, &args).await,
        "run_query" => crate::workflow::query(app, &args).await,
        "preview_action" => Ok(json!({"effect": crate::workflow::action(app,&args).await?.0})),
        "get_workspace" => app.sidebar().await,
        "get_page" => {
            let id = str_arg(&args, "id")?;
            let markdown = opt(&args, "format") == Some("markdown");
            let mut page = app.get_page(id, true).await?;
            if markdown {
                if let Some(blocks) = page.get("blocks").and_then(Json::as_array) {
                    page["markdown"] = json!(markdown::export(blocks));
                }
                if let Some(obj) = page.as_object_mut() {
                    obj.remove("blocks");
                }
            }
            Ok(page)
        }
        "page_history" => {
            app.page_history(
                str_arg(&args, "id")?,
                opt(&args, "revision"),
                opt(&args, "format") == Some("blocks"),
            )
            .await
        }
        "get_block" => {
            let id = str_arg(&args, "id")?;
            let attrs = app.attrs(id).await?;
            if attrs.is_empty() {
                bail!("no block {id}");
            }
            let mut block = App::block_json(id, &attrs);
            block["children"] = json!(app.block_tree(id).await?);
            block["page"] = json!(app.container(id).await?);
            Ok(block)
        }
        "search" => {
            let limit = args.get("limit").and_then(Json::as_u64).unwrap_or(20) as usize;
            let root = args
                .get("page_root")
                .map(|_| str_arg(&args, "page_root"))
                .transpose()?;
            app.search(opt(&args, "query").unwrap_or(""), limit, root)
                .await
        }
        "search_passages" => {
            let queries: Vec<String> = serde_json::from_value(args["queries"].clone())?;
            app.search_passages(str_arg(&args, "page_root")?, &queries)
                .await
        }
        "related_passages" => {
            app.related_passages(
                str_arg(&args, "id")?,
                str_arg(&args, "text")?,
                args["semantic"]
                    .as_bool()
                    .unwrap_or_else(|| std::env::var_os("NOTION_MINILM_DIR").is_some()),
            )
            .await
        }
        "list_trash" => app.trash().await,
        "get_board" => app.get_board(str_arg(&args, "id")?).await,
        "get_handoff" => app.get_handoff(str_arg(&args, "id")?).await,
        "get_database" => app.get_database(str_arg(&args, "id")?).await,
        "query_database" => app.query_database(str_arg(&args, "id")?, &args).await,
        "list_comments" => app.comments_for(str_arg(&args, "page")?).await,
        "list_members" => app.list_members().await,
        "undo" => app.undo().await,
        "redo" => app.redo().await,
        "batch" => {
            let Some(list) = args.get("commands").and_then(Json::as_array) else {
                bail!("missing argument `commands`");
            };
            for item in list {
                let cmd = str_arg(item, "command")?;
                if matches!(cmd, "batch" | "undo" | "redo") || is_read(cmd) {
                    bail!("{cmd} cannot run inside a batch");
                }
            }
            let mut forward = Vec::new();
            let mut inverse = Vec::new();
            let mut results = Vec::new();
            let mut failed = None;
            for item in list {
                let cmd = str_arg(item, "command")?;
                let step = async {
                    let plan =
                        plan(app, cmd, item.get("args").cloned().unwrap_or(json!({}))).await?;
                    let result = plan.result.clone();
                    Ok::<_, anyhow::Error>((result, app.commit_plan(plan.changes).await?))
                }
                .await;
                match step {
                    Ok((result, (f, i))) => {
                        results.push(result);
                        forward.extend(f);
                        inverse.splice(0..0, i);
                    }
                    Err(e) => {
                        failed = Some(anyhow!("{cmd}: {e}"));
                        break;
                    }
                }
            }
            // What committed before a failure stays committed: record it
            // for undo and tell open tabs, then report the failure.
            if !results.is_empty() {
                let steps = app.store.take_steps().await;
                app.record(forward, inverse, steps, None).await;
                app.notify("batch");
            }
            if let Some(e) = failed {
                bail!(
                    "{e} (the {} command(s) before it in the batch were applied; undo reverts them)",
                    results.len()
                );
            }
            Ok(json!({ "results": results }))
        }
        _ => {
            if !catalog().iter().any(|c| c.name == name) {
                bail!("unknown command {name}");
            }
            let plan = plan(app, name, args.clone()).await?;
            let mut result = app.apply(name, plan).await?;
            // A text save answers the version it made, for the next save to
            // be typed against.
            if (name == "update_block" || name == "update_page")
                && result.get("heads").is_none()
                && (args.get("text").is_some() || args.get("title").is_some())
                && let Some(id) = args.get("id").and_then(Json::as_str)
                && let Some(heads) = app.store.text_heads(id).await
            {
                result["heads"] = json!(heads);
            }
            Ok(result)
        }
    }
}

fn is_read(name: &str) -> bool {
    catalog().iter().any(|c| c.name == name && c.read_only)
}

/// Plan a write command: the changes it makes and what it answers.
pub async fn plan(app: &App, name: &str, args: Json) -> Result<Plan> {
    match name {
        "define_operation" => crate::workflow::define(app, &args).await,
        "run_action" => Ok(crate::workflow::action(app, &args).await?.1),
        "create_page" => {
            let parent = opt(&args, "parent").unwrap_or(WORKSPACE).to_string();
            let mut spec = BlockSpec::from_json(&json!({
                "type": "page",
                "id": args.get("id"),
                "text": opt(&args, "title").unwrap_or(""),
                "icon": args.get("icon"),
            }))?;
            spec.children = if let Some(md) = opt(&args, "content") {
                markdown::import(md)
            } else if let Some(Json::Array(blocks)) = args.get("blocks") {
                blocks
                    .iter()
                    .map(BlockSpec::from_json)
                    .collect::<Result<_>>()?
            } else {
                Vec::new()
            };
            let mut plan = app
                .plan_insert(&parent, opt(&args, "after"), opt(&args, "before"), &[spec])
                .await?;
            let id = plan.result["ids"][0]
                .as_str()
                .unwrap_or_default()
                .to_string();
            if let Some(cover) = opt(&args, "cover") {
                let extra = app.plan_cover(&id, cover)?;
                plan.changes.extend(extra);
            }
            match opt(&args, "layout") {
                None => {}
                Some(layout @ "board") => plan.changes.push(crate::store::Change::Set(
                    crate::store::entity(&id)?,
                    crate::schema::LAYOUT.into(),
                    dialog_corpus::Value::String(layout.into()),
                )),
                Some(other) => bail!("unknown layout {other}"),
            }
            plan.result = json!({ "id": id });
            Ok(plan)
        }
        "update_page" => app.plan_update_block(str_arg(&args, "id")?, &args).await,
        "add_to_board" => app.plan_add_to_board(str_arg(&args, "id")?, &args).await,
        "ship" => app.plan_ship(&args).await,
        "submit_return" => app.plan_submit_return(str_arg(&args, "id")?, &args).await,
        "close_handoff" => app.plan_close_handoff(str_arg(&args, "id")?).await,
        "update_board" => app.plan_update_board(str_arg(&args, "id")?, &args).await,
        "insert_blocks" => {
            let Some(Json::Array(blocks)) = args.get("blocks") else {
                bail!("missing argument `blocks`");
            };
            let specs: Vec<BlockSpec> = blocks
                .iter()
                .map(BlockSpec::from_json)
                .collect::<Result<_>>()?;
            app.plan_insert(
                str_arg(&args, "parent")?,
                opt(&args, "after"),
                opt(&args, "before"),
                &specs,
            )
            .await
        }
        "append_markdown" => {
            let specs = markdown::import(str_arg(&args, "markdown")?);
            if specs.is_empty() {
                bail!("the markdown has no blocks");
            }
            app.plan_insert(
                str_arg(&args, "parent")?,
                opt(&args, "after"),
                opt(&args, "before"),
                &specs,
            )
            .await
        }
        "restore_page_version" => {
            app.plan_restore_version(
                str_arg(&args, "id")?,
                str_arg(&args, "revision")?,
                str_arg(&args, "expected_revision")?,
            )
            .await
        }
        "replace_page_content" => {
            let id = str_arg(&args, "id")?;
            let keep = ["page", "database"];
            let old: Vec<String> = app
                .children(id)
                .await?
                .into_iter()
                .filter(|(_, a)| {
                    !matches!(a.get(crate::schema::TYPE), Some(dialog_corpus::Value::String(t)) if keep.contains(&t.as_str()))
                })
                .map(|(cid, _)| cid)
                .collect();
            let mut plan = if old.is_empty() {
                Plan::new(Vec::new(), json!({}))
            } else {
                app.plan_delete(&old).await?
            };
            let specs = markdown::import(str_arg(&args, "markdown")?);
            if !specs.is_empty() {
                let insert = app.plan_insert(id, None, None, &specs).await?;
                plan.changes.extend(insert.changes);
                plan.result = insert.result;
            }
            Ok(plan)
        }
        "update_block" => app.plan_update_block(str_arg(&args, "id")?, &args).await,
        "move_blocks" => {
            app.plan_move(
                &ids_arg(&args)?,
                str_arg(&args, "parent")?,
                opt(&args, "after"),
                opt(&args, "before"),
            )
            .await
        }
        "delete_blocks" => app.plan_delete(&ids_arg(&args)?).await,
        "duplicate" => app.plan_duplicate(str_arg(&args, "id")?).await,
        "trash_page" => app.plan_trash(str_arg(&args, "id")?, true).await,
        "restore_page" => app.plan_trash(str_arg(&args, "id")?, false).await,
        "delete_forever" => {
            let id = str_arg(&args, "id")?;
            let attrs = app.attrs(id).await?;
            if !matches!(
                attrs.get(crate::schema::TRASHED),
                Some(dialog_corpus::Value::Boolean(true))
            ) {
                bail!("{id} is not in the trash; trash_page it first");
            }
            app.plan_delete(&[id.to_string()]).await
        }
        "create_database" => app.plan_create_database(&args).await,
        "add_property" => {
            app.plan_add_property(str_arg(&args, "database")?, &args)
                .await
        }
        "update_property" => {
            app.plan_update_property(
                str_arg(&args, "database")?,
                str_arg(&args, "property")?,
                &args,
            )
            .await
        }
        "delete_property" => {
            app.plan_delete_property(str_arg(&args, "database")?, str_arg(&args, "property")?)
                .await
        }
        "create_row" => {
            let db = str_arg(&args, "database")?;
            let mut plan = app.plan_create_row(db, &args).await?;
            if let Some(md) = opt(&args, "content") {
                let specs = markdown::import(md);
                let row = plan.result["id"].as_str().unwrap_or_default().to_string();
                let mut ids = Vec::new();
                let keys = crate::order::sequence(None, None, specs.len());
                let now = crate::model::now_ms();
                for (spec, key) in specs.iter().zip(keys) {
                    app.spec_changes_pub(spec, &row, key, now, &mut ids, &mut plan.changes)?;
                }
            }
            Ok(plan)
        }
        "update_row" => {
            let values = args
                .get("values")
                .cloned()
                .ok_or_else(|| anyhow!("missing argument `values`"))?;
            app.plan_update_row(str_arg(&args, "id")?, &values).await
        }
        "add_view" => app.plan_add_view(str_arg(&args, "database")?, &args).await,
        "update_view" => app.plan_update_view(str_arg(&args, "id")?, &args).await,
        "delete_view" => app.plan_delete_view(str_arg(&args, "id")?).await,
        "add_comment" => {
            app.plan_add_comment(str_arg(&args, "target")?, str_arg(&args, "text")?)
                .await
        }
        "update_comment" => app.plan_update_comment(str_arg(&args, "id")?, &args).await,
        "update_workspace" => app.plan_workspace(&args).await,
        other => bail!("{other} is not a write command"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::Store;

    async fn app() -> App {
        let dir =
            std::env::temp_dir().join(format!("notion-dialog-test-{}", crate::model::new_id()));
        App::new(Store::open(dir.to_str().unwrap()).await.unwrap())
    }

    #[tokio::test]
    async fn copied_offer_follows_only_a_live_supersedes_edge() {
        let app = app().await;
        for (id, content) in [
            ("first", "Ten days."),
            ("second", "Two weeks."),
            ("flyer", "Copied from [First](page:first)."),
            (
                "pitch",
                "Are violet trials still ten days?\n\nAdapted from [Flyer](page:flyer).",
            ),
        ] {
            run(
                &app,
                "create_page",
                json!({"id":id,"title":id,"content":content}),
            )
            .await
            .unwrap();
        }
        run(&app,"create_database",json!({"id":"register","title":"Terms","properties":[{"name":"Source passage","type":"url"}]})).await.unwrap();
        run(&app,"add_property",json!({"database":"register","name":"Supersedes","type":"relation","relation":"register"})).await.unwrap();
        let mut blocks = Vec::new();
        for (id, source) in [("older", "first"), ("newer", "second")] {
            let page = app.get_page(source, true).await.unwrap();
            let block = page["blocks"][0]["id"].as_str().unwrap();
            blocks.push(block.to_owned());
            run(&app,"create_row",json!({"database":"register","id":id,"title":id,"values":{"Source passage":format!("http://localhost/page-{source}#{block}")}})).await.unwrap();
        }
        let probe = "Are violet trials still ten days?";
        let lookup = || app.related_passages("desk", probe, false);
        assert_eq!(lookup().await.unwrap()[0]["id"], "pitch");
        run(
            &app,
            "update_row",
            json!({"id":"newer","values":{"Supersedes":["older"]}}),
        )
        .await
        .unwrap();
        assert_eq!(lookup().await.unwrap()[0]["block"], blocks[1]);
        run(
            &app,
            "update_row",
            json!({"id":"newer","values":{"Supersedes":[]}}),
        )
        .await
        .unwrap();
        assert_eq!(lookup().await.unwrap()[0]["id"], "pitch");
    }

    #[tokio::test]
    async fn it_keeps_a_markdown_table_as_rows_of_cells() {
        let app = app().await;
        let md = "| Feature | MCP |\n| --- | --- |\n| Sign in | ✓ |\n| Share | ◐ |\n";
        run(
            &app,
            "create_page",
            json!({"id":"matrix","title":"Matrix","content":md}),
        )
        .await
        .unwrap();
        let page = app.get_page("matrix", true).await.unwrap();
        let table = &page["blocks"][0];
        assert_eq!(table["type"], "table");
        let rows = table["children"].as_array().unwrap();
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[1]["cells"], json!(["Sign in", "✓"]));
        let row = rows[2]["id"].as_str().unwrap();
        run(
            &app,
            "update_block",
            json!({"id": row, "cells": ["Share", "✓ a|b"]}),
        )
        .await
        .unwrap();
        let markdown = run(&app, "get_page", json!({"id":"matrix","format":"markdown"}))
            .await
            .unwrap();
        assert!(
            markdown.to_string().contains("| Share | ✓ a\\\\|b |"),
            "{markdown}"
        );
        let err = run(
            &app,
            "update_block",
            json!({"id": row, "type": "paragraph"}),
        )
        .await
        .unwrap_err();
        assert!(err.to_string().contains("cannot change type"), "{err}");
    }

    #[tokio::test]
    async fn it_dispatches_every_catalog_command() {
        let app = app().await;
        for command in catalog() {
            let err = run(&app, command.name, json!({}))
                .await
                .err()
                .map(|e| e.to_string());
            if let Some(err) = err {
                assert!(
                    !err.contains("unknown command") && !err.contains("is not a write command"),
                    "{} is listed but not handled: {err}",
                    command.name
                );
            }
        }
    }

    #[tokio::test]
    async fn it_writes_pages_as_markdown_and_undoes() {
        let app = app().await;
        let page = run(
            &app,
            "create_page",
            json!({ "title": "Plan", "content": "# Goals\n- [ ] ship\n    - tests\n" }),
        )
        .await
        .unwrap();
        let id = page["id"].as_str().unwrap();
        let md = run(&app, "get_page", json!({ "id": id, "format": "markdown" }))
            .await
            .unwrap();
        assert_eq!(md["markdown"], "# Goals\n\n- [ ] ship\n    - tests\n");

        let json_page = run(&app, "get_page", json!({ "id": id })).await.unwrap();
        let heading = json_page["blocks"][0]["id"].as_str().unwrap().to_string();
        run(
            &app,
            "update_block",
            json!({ "id": heading, "text": "Aims" }),
        )
        .await
        .unwrap();
        run(
            &app,
            "update_block",
            json!({ "id": heading, "text": "Aims!" }),
        )
        .await
        .unwrap();
        run(&app, "undo", json!({})).await.unwrap();
        let block = run(&app, "get_block", json!({ "id": heading }))
            .await
            .unwrap();
        assert_eq!(
            block["text"], "Goals",
            "typing into one block undoes as one step"
        );
        run(&app, "redo", json!({})).await.unwrap();
        let block = run(&app, "get_block", json!({ "id": heading }))
            .await
            .unwrap();
        assert_eq!(block["text"], "Aims!");
    }

    #[tokio::test]
    async fn it_marks_pages_edited_now_when_undoing_or_redoing() {
        let app = app().await;
        let edited = |page: Json| page["edited"].as_i64().unwrap();
        let id = run(&app, "create_page", json!({ "title": "A" }))
            .await
            .unwrap()["id"]
            .as_str()
            .unwrap()
            .to_string();
        run(&app, "update_page", json!({ "id": id, "title": "B" }))
            .await
            .unwrap();
        let after_edit = edited(run(&app, "get_page", json!({ "id": id })).await.unwrap());
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        run(&app, "undo", json!({})).await.unwrap();
        let page = run(&app, "get_page", json!({ "id": id })).await.unwrap();
        assert_eq!(page["title"], "A");
        let after_undo = edited(page);
        assert!(after_undo > after_edit, "undo is an edit made now");
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        run(&app, "redo", json!({})).await.unwrap();
        let after_redo = edited(run(&app, "get_page", json!({ "id": id })).await.unwrap());
        assert!(after_redo > after_undo, "so is redo");
    }

    #[tokio::test]
    async fn it_marks_pages_edited_when_blocks_are_duplicated_or_moved() {
        let app = app().await;
        let edited = |page: Json| page["edited"].as_i64().unwrap();
        let a = run(
            &app,
            "create_page",
            json!({ "title": "A", "content": "one\n" }),
        )
        .await
        .unwrap()["id"]
            .as_str()
            .unwrap()
            .to_string();
        let b = run(&app, "create_page", json!({ "title": "B" }))
            .await
            .unwrap()["id"]
            .as_str()
            .unwrap()
            .to_string();
        let page_a = run(&app, "get_page", json!({ "id": a })).await.unwrap();
        let block = page_a["blocks"][0]["id"].as_str().unwrap().to_string();
        let before_a = edited(page_a);
        let before_b = edited(run(&app, "get_page", json!({ "id": b })).await.unwrap());

        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        run(&app, "duplicate", json!({ "id": block }))
            .await
            .unwrap();
        let after_dup = edited(run(&app, "get_page", json!({ "id": a })).await.unwrap());
        assert!(after_dup > before_a, "duplicating a block edits its page");

        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        run(&app, "move_blocks", json!({ "ids": [block], "parent": b }))
            .await
            .unwrap();
        let after_move_a = edited(run(&app, "get_page", json!({ "id": a })).await.unwrap());
        let after_move_b = edited(run(&app, "get_page", json!({ "id": b })).await.unwrap());
        assert!(
            after_move_a > after_dup,
            "moving a block out edits the page it left"
        );
        assert!(
            after_move_b > before_b,
            "moving a block in edits the page it joined"
        );
    }

    #[tokio::test]
    async fn it_batches_dependent_commands_as_one_undo_step() {
        let app = app().await;
        let page = run(
            &app,
            "create_page",
            json!({ "title": "P", "content": "one\ntwo\n" }),
        )
        .await
        .unwrap();
        let id = page["id"].as_str().unwrap();
        let blocks = run(&app, "get_page", json!({ "id": id })).await.unwrap()["blocks"].clone();
        let (one, two) = (
            blocks[0]["id"].as_str().unwrap(),
            blocks[1]["id"].as_str().unwrap(),
        );
        run(
            &app,
            "batch",
            json!({ "commands": [
                { "command": "insert_blocks", "args": { "parent": one, "blocks": [{ "id": "kid-1", "type": "paragraph", "text": "child" }] } },
                { "command": "update_block", "args": { "id": "kid-1", "text": "child!" } },
                { "command": "move_blocks", "args": { "ids": [two], "parent": one } }
            ] }),
        )
        .await
        .unwrap();
        let md = run(&app, "get_page", json!({ "id": id, "format": "markdown" }))
            .await
            .unwrap();
        assert_eq!(md["markdown"], "one\n    child!\n    two\n");
        run(&app, "undo", json!({})).await.unwrap();
        let md = run(&app, "get_page", json!({ "id": id, "format": "markdown" }))
            .await
            .unwrap();
        assert_eq!(md["markdown"], "one\n\ntwo\n");
    }

    #[tokio::test]
    async fn it_keeps_both_writers_typing_in_one_paragraph() {
        use crate::text::Mode;
        for mode in [Mode::Plain, Mode::Rebase, Mode::AmChanges, Mode::AmDoc] {
            let dir =
                std::env::temp_dir().join(format!("notion-dialog-test-{}", crate::model::new_id()));
            let dir = dir.to_str().unwrap().to_owned();
            let open = async || App::new(Store::open(&dir).await.unwrap().with_text_mode(mode));
            let app = open().await;
            run(&app, "create_page", json!({"id":"doc","title":"Doc","blocks":[{"id":"para","type":"paragraph","text":""}]})).await.unwrap();
            let base = "The quick brown fox";
            let first = run(&app, "update_block", json!({"id":"para","text":base}))
                .await
                .unwrap();
            // Both start from the same version.
            // A save typed against `from` (an earlier answer and its text),
            // or against the first version.
            let save = async |app: &App, text: &str, from: Option<(&Json, &str)>| {
                let (answer, was) = from.unwrap_or((&first, base));
                let mut args = json!({"id":"para","text":text});
                match mode {
                    Mode::Rebase => args["base_text"] = json!(was),
                    Mode::AmChanges | Mode::AmDoc => args["base"] = answer["heads"].clone(),
                    Mode::Plain => {}
                }
                run(app, "update_block", args).await.unwrap()
            };
            save(&app, "Then the quick brown fox", None).await;
            let b = save(&app, "The quick brown fox jumped", None).await;
            // B's save was merged; B types on from its own version, which
            // lacks A's word.
            save(
                &app,
                "The very quick brown fox jumped",
                Some((&b, "The quick brown fox jumped")),
            )
            .await;
            let text = async |app: &App| {
                run(app, "get_page", json!({"id":"doc"})).await.unwrap()["blocks"][0]["text"]
                    .clone()
            };
            if mode == Mode::Plain {
                assert_eq!(
                    text(&app).await,
                    json!("The very quick brown fox jumped"),
                    "{mode:?}"
                );
                continue;
            }
            assert_eq!(
                text(&app).await,
                json!("Then the very quick brown fox jumped"),
                "{mode:?}"
            );
            // A save from that version still merges after the store reopens.
            drop(app);
            let app = open().await;
            if mode.automerge() {
                save(&app, "The quick red fox", None).await;
                assert_eq!(
                    text(&app).await,
                    json!("Then the very quick red fox jumped"),
                    "{mode:?}"
                );
                // A reader opening the page afresh can save against the
                // version it read.
                drop(app);
                let app = open().await;
                let page = run(&app, "get_page", json!({"id":"doc"})).await.unwrap();
                let read = &page["blocks"][0];
                assert!(read["heads"].is_string(), "{mode:?}");
                let mut args = json!({"id":"para","text":"Then the very quick red fox jumped!"});
                args["base"] = read["heads"].clone();
                run(&app, "update_block", args).await.unwrap();
                assert_eq!(
                    text(&app).await,
                    json!("Then the very quick red fox jumped!"),
                    "{mode:?}"
                );
            }
        }
    }

    #[tokio::test]
    async fn it_merges_saves_to_text_written_before_automerge() {
        use crate::text::Mode;
        let dir =
            std::env::temp_dir().join(format!("notion-dialog-test-{}", crate::model::new_id()));
        let dir = dir.to_str().unwrap().to_owned();
        let open = async |mode| App::new(Store::open(&dir).await.unwrap().with_text_mode(mode));
        let app = open(Mode::Plain).await;
        run(&app, "create_page", json!({"id":"doc","title":"Doc","blocks":[{"id":"para","type":"paragraph","text":"The quick brown fox"}]})).await.unwrap();
        drop(app);
        let app = open(Mode::AmChanges).await;
        let page = run(&app, "get_page", json!({"id":"doc"})).await.unwrap();
        // No version was ever stored; both writers name the text as it was.
        assert!(page["blocks"][0].get("heads").is_none());
        let save = async |text: &str, base: &Json| {
            run(
                &app,
                "update_block",
                json!({"id":"para","text":text,"base":base}),
            )
            .await
            .unwrap()
        };
        save("Then the quick brown fox", &json!("")).await;
        let b = save("The quick brown fox jumped", &json!("")).await;
        assert_eq!(b["text"], json!("Then the quick brown fox jumped"));
        // B shows the merged text and types on from its version.
        let next = save("Then the quick brown fox jumped!", &b["merged_heads"]).await;
        assert_eq!(next["text"], json!("Then the quick brown fox jumped!"));
    }

    #[tokio::test]
    async fn it_merges_the_first_saves_to_a_new_paragraph() {
        let app = app().await;
        run(
            &app,
            "create_page",
            json!({"id":"doc","title":"Doc","blocks":[]}),
        )
        .await
        .unwrap();
        run(&app, "insert_blocks", json!({"parent":"doc","blocks":[{"id":"fresh","type":"paragraph","text":"The quick brown fox"}]})).await.unwrap();
        // Neither writer has read a version: both name the text they inserted or saw.
        let save = async |text: &str| {
            run(
                &app,
                "update_block",
                json!({"id":"fresh","text":text,"base":""}),
            )
            .await
            .unwrap()
        };
        save("Then the quick brown fox").await;
        let b = save("The quick brown fox jumped").await;
        assert_eq!(b["text"], json!("Then the quick brown fox jumped"));
    }

    #[tokio::test]
    async fn it_merges_two_writers_renaming_one_page() {
        let app = app().await;
        run(
            &app,
            "create_page",
            json!({"id":"doc","title":"Weekly notes","blocks":[]}),
        )
        .await
        .unwrap();
        let page = run(&app, "get_page", json!({"id":"doc"})).await.unwrap();
        let read = page["heads"].clone();
        assert!(read.is_string(), "{page}");
        let rename = async |title: &str, base: &Json| {
            run(
                &app,
                "update_page",
                json!({"id":"doc","title":title,"base":base}),
            )
            .await
            .unwrap()
        };
        rename("Weekly team notes", &read).await;
        let b = rename("Weekly notes, draft", &read).await;
        assert_eq!(b["text"], json!("Weekly team notes, draft"));
        assert!(
            b["heads"].is_string() && b["merged_heads"].is_string(),
            "{b}"
        );
        let next = rename("Weekly team notes, draft 2", &b["merged_heads"]).await;
        assert_eq!(next["text"], json!("Weekly team notes, draft 2"));
    }

    #[tokio::test]
    async fn it_shows_comments_on_the_page_whose_blocks_they_are_on() {
        let app = app().await;
        run(&app, "create_page", json!({"id":"outer","title":"Outer","blocks":[{"id":"top","type":"paragraph","text":"top"}]})).await.unwrap();
        run(&app, "create_page", json!({"id":"inner","parent":"outer","title":"Inner","blocks":[{"id":"list","type":"toggle","text":"list","children":[{"id":"deep","type":"paragraph","text":"deep"}]}]})).await.unwrap();
        run(
            &app,
            "add_comment",
            json!({"target":"deep","text":"on deep"}),
        )
        .await
        .unwrap();
        run(
            &app,
            "add_comment",
            json!({"target":"inner","text":"on the page"}),
        )
        .await
        .unwrap();
        run(&app, "add_comment", json!({"target":"top","text":"on top"}))
            .await
            .unwrap();
        let texts = |comments: &Json| {
            comments
                .as_array()
                .unwrap()
                .iter()
                .map(|c| c["text"].clone())
                .collect::<Vec<_>>()
        };
        let inner = run(&app, "get_page", json!({"id":"inner"})).await.unwrap();
        assert_eq!(
            texts(&inner["comments"]),
            vec![json!("on deep"), json!("on the page")]
        );
        let listed = run(&app, "list_comments", json!({"page":"inner"}))
            .await
            .unwrap();
        assert_eq!(texts(&listed), texts(&inner["comments"]));
        let outer = run(&app, "get_page", json!({"id":"outer"})).await.unwrap();
        assert_eq!(texts(&outer["comments"]), vec![json!("on top")]);
    }

    #[tokio::test]
    async fn it_keeps_backlinks_current_as_mentions_change() {
        let app = app().await;
        run(&app, "create_page", json!({"id":"target","title":"Target"}))
            .await
            .unwrap();
        run(&app, "create_page", json!({"id":"source","title":"Source","blocks":[{"id":"line","type":"paragraph","text":"nothing yet"}]})).await.unwrap();
        let backlinks = async || {
            let page = run(&app, "get_page", json!({"id":"target"})).await.unwrap();
            page["backlinks"]
                .as_array()
                .unwrap()
                .iter()
                .map(|p| p["id"].clone())
                .collect::<Vec<_>>()
        };
        assert!(backlinks().await.is_empty());
        run(
            &app,
            "update_block",
            json!({"id":"line","text":"see [Target](page:target)"}),
        )
        .await
        .unwrap();
        assert_eq!(backlinks().await, vec![json!("source")]);
        run(
            &app,
            "update_block",
            json!({"id":"line","text":"no longer"}),
        )
        .await
        .unwrap();
        assert!(backlinks().await.is_empty());
    }

    #[tokio::test]
    async fn it_names_the_pages_an_edit_reaches_in_its_event() {
        let app = app().await;
        run(&app, "create_page", json!({"id":"home","title":"Home"}))
            .await
            .unwrap();
        run(&app, "create_page", json!({"id":"note","parent":"home","title":"Note","blocks":[{"id":"line","type":"paragraph","text":"one"}]})).await.unwrap();
        let db = run(
            &app,
            "create_database",
            json!({"parent":"home","inline":true,"title":"Tasks"}),
        )
        .await
        .unwrap();
        let db = db["id"].as_str().unwrap().to_owned();
        let row = run(&app, "create_row", json!({"database":db,"title":"A"}))
            .await
            .unwrap();
        let row = row["id"].as_str().unwrap().to_owned();
        let mut events = app.events.subscribe();
        let mut next = async |command: &str, args: Json| {
            run(&app, command, args).await.unwrap();
            let event: Json = serde_json::from_str(&events.recv().await.unwrap()).unwrap();
            (event["pages"].clone(), event["tree"].clone())
        };
        // Typing reaches only its page, and not the sidebar.
        assert_eq!(
            next("update_block", json!({"id":"line","text":"two"})).await,
            (json!(["note"]), json!(false))
        );
        // A title shows on the page, in its parent, and in the sidebar.
        assert_eq!(
            next("update_page", json!({"id":"note","title":"Notes"})).await,
            (json!(["home", "note"]), json!(true))
        );
        assert_eq!(
            next("add_comment", json!({"target":"line","text":"why?"}))
                .await
                .0,
            json!(["note"])
        );
        // A row shows in its database, which shows on the page holding it.
        let mut want = vec![db.clone(), row.clone(), "home".to_owned()];
        want.sort();
        assert_eq!(
            next("update_page", json!({"id":row,"title":"B"})).await.0,
            json!(want)
        );
        assert_eq!(next("undo", json!({})).await.0, json!(want));
    }

    #[tokio::test]
    async fn it_keeps_version_history_current_as_edits_arrive() {
        let dir =
            std::env::temp_dir().join(format!("notion-dialog-test-{}", crate::model::new_id()));
        let dir = dir.to_str().unwrap().to_owned();
        let app = App::new(Store::open(&dir).await.unwrap());
        run(&app, "create_page", json!({"id":"slip","title":"Intake","blocks":[{"id":"wait","type":"paragraph","text":"17 hours"}]})).await.unwrap();
        let first = run(&app, "page_history", json!({"id":"slip"}))
            .await
            .unwrap();
        assert_eq!(first["versions"].as_array().unwrap().len(), 1);
        // Edits after history was read are picked up.
        for text in ["11 hours", "9 hours", "8 hours"] {
            run(&app, "update_block", json!({"id":"wait","text":text}))
                .await
                .unwrap();
        }
        run(&app, "create_page", json!({"title":"Unrelated"}))
            .await
            .unwrap();
        let caught_up = run(&app, "page_history", json!({"id":"slip"}))
            .await
            .unwrap();
        assert_eq!(caught_up["versions"].as_array().unwrap().len(), 4);
        drop(app);
        // The same as reading the whole history afresh.
        let fresh = App::new(Store::open(&dir).await.unwrap());
        let full = run(&fresh, "page_history", json!({"id":"slip"}))
            .await
            .unwrap();
        assert_eq!(caught_up, full);
    }

    #[tokio::test]
    async fn page_history_reads_committed_text_and_structure() {
        let app = app().await;
        run(&app, "create_page", json!({"id":"slip","title":"Intake","blocks":[{"id":"rule","type":"heading_2","text":"Hold"},{"id":"wait","type":"paragraph","text":"17 hours"}]})).await.unwrap();
        run(&app, "update_block", json!({"id":"wait","text":"11 hours"}))
            .await
            .unwrap();
        run(&app, "move_blocks", json!({"ids":["wait"],"parent":"rule"}))
            .await
            .unwrap();
        run(&app, "create_page", json!({"title":"Unrelated change"}))
            .await
            .unwrap();
        app.clear_history().await;
        let list = run(&app, "page_history", json!({"id":"slip"}))
            .await
            .unwrap();
        let versions = list["versions"].as_array().unwrap();
        assert_eq!(versions.len(), 3);
        for (v, expected) in versions.iter().zip([
            "## Hold\n    11 hours\n",
            "## Hold\n\n11 hours\n",
            "## Hold\n\n17 hours\n",
        ]) {
            let result = run(
                &app,
                "page_history",
                json!({"id":"slip","revision":v["revision"]}),
            )
            .await
            .unwrap();
            assert_eq!(result["markdown"], expected);
        }
        assert!(
            run(
                &app,
                "page_history",
                json!({"id":"slip","revision":"unknown"})
            )
            .await
            .is_err()
        );
    }

    #[tokio::test]
    async fn restoring_content_creates_an_undoable_version() {
        let app = app().await;
        run(&app,"create_page",json!({"id":"slip","title":"Original","blocks":[{"id":"wait","type":"paragraph","text":"17 hours"},{"id":"step","type":"to_do","text":"Rinse","checked":true}]})).await.unwrap();
        let history = || run(&app, "page_history", json!({"id":"slip"}));
        let first = history().await.unwrap()["versions"][0]["revision"].clone();
        run(
            &app,
            "update_page",
            json!({"id":"slip","title":"New title"}),
        )
        .await
        .unwrap();
        run(&app, "update_block", json!({"id":"wait","text":"11 hours"}))
            .await
            .unwrap();
        run(&app, "delete_blocks", json!({"ids":["step"]}))
            .await
            .unwrap();
        run(
            &app,
            "create_page",
            json!({"id":"child","parent":"slip","title":"Independent"}),
        )
        .await
        .unwrap();
        run(&app,"insert_blocks",json!({"parent":"slip","blocks":[{"id":"extra","type":"paragraph","text":"New instruction"}]})).await.unwrap();
        let versions = history().await.unwrap()["versions"].clone();
        let restore = |expected: &Json| {
            run(
                &app,
                "restore_page_version",
                json!({"id":"slip","revision":first,"expected_revision":expected}),
            )
        };
        assert!(restore(&first).await.is_err());
        restore(&versions[0]["revision"]).await.unwrap();
        let page = run(&app, "get_page", json!({"id":"slip"})).await.unwrap();
        assert_eq!(page["title"], "Original");
        let blocks = page["blocks"].as_array().unwrap();
        assert!(
            blocks
                .iter()
                .any(|b| b["id"] == "wait" && b["text"] == "17 hours")
        );
        assert!(
            blocks
                .iter()
                .any(|b| b["id"] == "step" && b["checked"] == true)
        );
        assert!(
            blocks
                .iter()
                .any(|b| b["id"] == "child" && b["text"] == "Independent")
        );
        assert!(!blocks.iter().any(|b| b["id"] == "extra"));
        assert_eq!(
            history().await.unwrap()["versions"][1]["revision"],
            versions[0]["revision"]
        );
        run(&app, "undo", json!({})).await.unwrap();
        let restored = run(&app, "get_page", json!({"id":"slip"})).await.unwrap();
        assert_eq!(restored["title"], "New title");
        assert!(
            restored["blocks"]
                .as_array()
                .unwrap()
                .iter()
                .any(|b| b["id"] == "extra")
        );
    }

    #[tokio::test]
    async fn passage_search_scopes_blocks_and_comments_before_ranking() {
        let app = app().await;
        for id in ["root", "outside"] {
            run(&app, "create_page", json!({"id":id, "title":id}))
                .await
                .unwrap();
        }
        run(
            &app,
            "create_page",
            json!({"id":"child","parent":"root","blocks":[
            {"id":"first","type":"paragraph","text":"Open policy paragraph"},
            {"id":"other","type":"paragraph","text":"Open policy appendix"}]}),
        )
        .await
        .unwrap();
        for target in ["first", "outside"] {
            run(
                &app,
                "add_comment",
                json!({"target":target,"text":"Review paused"}),
            )
            .await
            .unwrap();
        }
        let args = json!({"page_root":"root","queries":["policy","paused"]});
        let found = run(&app, "search_passages", args.clone()).await.unwrap();
        assert_eq!(found[0]["results"].as_array().unwrap().len(), 2);
        let comments = found[1]["results"].as_array().unwrap();
        assert_eq!(comments.len(), 1);
        assert!(comments[0]["comment"].is_string());
        assert_eq!(comments[0]["page"], "child");
        assert_eq!(comments[0]["block"], "first");
        run(&app, "trash_page", json!({"id":"child"}))
            .await
            .unwrap();
        for group in run(&app, "search_passages", args)
            .await
            .unwrap()
            .as_array()
            .unwrap()
        {
            assert_eq!(group["results"], json!([]));
        }
        assert!(
            run(
                &app,
                "search_passages",
                json!({"page_root":"root","queries":[]})
            )
            .await
            .is_err()
        );
    }

    #[tokio::test]
    async fn search_scopes_matches_before_limiting_results() {
        let app = app().await;
        for (id, parent, title) in [
            ("root", None, "Root"),
            ("child", Some("root"), "Child"),
            ("leaf", Some("child"), "Leaf"),
            ("other", None, "Needle"),
        ] {
            run(
                &app,
                "create_page",
                json!({"id":id, "title":title, "parent":parent, "content":"needle"}),
            )
            .await
            .unwrap();
        }
        let search = |args| run(&app, "search", args);
        let scoped = search(json!({"query":"needle","page_root":"child"}))
            .await
            .unwrap();
        let mut ids: Vec<_> = scoped
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["id"].as_str().unwrap())
            .collect();
        ids.sort_unstable();
        assert_eq!(ids, ["child", "leaf"]);
        let limited = search(json!({"query":"needle","page_root":"leaf","limit":1}))
            .await
            .unwrap();
        assert_eq!(limited[0]["id"], "leaf");
        let all = search(json!({"query":"needle","limit":1})).await.unwrap();
        assert_eq!(all[0]["id"], "other");
        assert!(search(json!({"query":"", "page_root":123})).await.is_err());
        run(&app, "trash_page", json!({"id":"root"})).await.unwrap();
        assert_eq!(
            search(json!({"query":"", "page_root":"child"}))
                .await
                .unwrap(),
            json!([])
        );
    }

    #[tokio::test]
    async fn it_searches_the_same_as_walking_the_tree_query_by_query() {
        let app = app().await;
        for (id, parent, title, content) in [
            (
                "root",
                None,
                "Needle root",
                "a body with needle and more\n\n- needle in a list\n- other",
            ),
            (
                "child",
                Some("root"),
                "Child",
                "Needle at the start of a line",
            ),
            ("leaf", Some("child"), "needle leaf", ""),
            ("gone", None, "Gone", "needle in the trash"),
            ("under", Some("gone"), "Under", "needle under the trash"),
            ("other", None, "Other", "nothing here"),
        ] {
            run(
                &app,
                "create_page",
                json!({"id":id, "title":title, "parent":parent, "content":content}),
            )
            .await
            .unwrap();
        }
        run(
            &app,
            "create_database",
            json!({"id":"needles","parent":"root","inline":true,"title":"Needles"}),
        )
        .await
        .unwrap();
        run(
            &app,
            "create_row",
            json!({"database":"needles","title":"needle row","content":"row needle"}),
        )
        .await
        .unwrap();
        run(&app, "trash_page", json!({"id":"gone"})).await.unwrap();
        let found = app.search("needle", 50, None).await.unwrap();
        let ids: Vec<&str> = found
            .as_array()
            .unwrap()
            .iter()
            .map(|hit| hit["id"].as_str().unwrap())
            .collect();
        assert!(ids.contains(&"leaf") && ids.contains(&"needles"), "{found}");
        assert!(!ids.contains(&"gone") && !ids.contains(&"under"), "{found}");
        for (query, root) in [
            ("", None),
            ("needle", None),
            ("NEEDLE", None),
            ("e", None),
            ("start of", None),
            ("missing", None),
            ("needle", Some("child")),
            ("", Some("root")),
            ("needle", Some("needles")),
        ] {
            for limit in [1, 3, 50] {
                let fast = app.search(query, limit, root).await.unwrap();
                let walked = app.search_reference(query, limit, root).await.unwrap();
                assert_eq!(
                    fast, walked,
                    "query {query:?} under {root:?}, limit {limit}"
                );
            }
        }
    }

    #[tokio::test]
    async fn it_trashes_restores_and_deletes_pages() {
        let app = app().await;
        let parent = run(&app, "create_page", json!({ "title": "Parent" }))
            .await
            .unwrap();
        let pid = parent["id"].as_str().unwrap();
        let child = run(
            &app,
            "create_page",
            json!({ "title": "Child", "parent": pid }),
        )
        .await
        .unwrap();
        let cid = child["id"].as_str().unwrap();
        run(&app, "trash_page", json!({ "id": pid })).await.unwrap();
        let ws = run(&app, "get_workspace", json!({})).await.unwrap();
        assert_eq!(ws["pages"].as_array().unwrap().len(), 0);
        let found = run(&app, "search", json!({ "query": "child" }))
            .await
            .unwrap();
        assert_eq!(
            found.as_array().unwrap().len(),
            0,
            "pages under a trashed page are hidden"
        );
        run(&app, "restore_page", json!({ "id": pid }))
            .await
            .unwrap();
        let ws = run(&app, "get_workspace", json!({})).await.unwrap();
        assert_eq!(ws["pages"][0]["children"][0]["id"], cid);
        assert!(
            run(&app, "delete_forever", json!({ "id": pid }))
                .await
                .is_err()
        );
        run(&app, "trash_page", json!({ "id": pid })).await.unwrap();
        run(&app, "delete_forever", json!({ "id": pid }))
            .await
            .unwrap();
        assert!(app.attrs(cid).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn it_keeps_database_rows_and_views_consistent() {
        let app = app().await;
        let db = run(
            &app,
            "create_database",
            json!({ "title": "Tasks", "properties": [{ "name": "Status", "type": "status" }, { "name": "Tags", "type": "multi_select" }, { "name": "Points", "type": "number" }, { "name": "Double", "type": "formula", "formula": "prop(\"Points\") * 2" }] }),
        )
        .await
        .unwrap();
        let db = db["id"].as_str().unwrap();
        run(&app, "create_row", json!({ "database": db, "title": "A", "values": { "Status": "Done", "Tags": ["x", "y"], "Points": 3 } })).await.unwrap();
        run(
            &app,
            "create_row",
            json!({ "database": db, "title": "B", "values": { "Points": "7" } }),
        )
        .await
        .unwrap();
        assert!(
            run(
                &app,
                "create_row",
                json!({ "database": db, "values": { "Status": "Bogus" } })
            )
            .await
            .is_err()
        );

        let schema = run(&app, "get_database", json!({ "id": db }))
            .await
            .unwrap();
        let tags = schema["properties"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["name"] == "Tags")
            .unwrap()
            .clone();
        assert_eq!(
            tags["options"].as_array().unwrap().len(),
            2,
            "new tags became options"
        );

        let rows = run(
            &app,
            "query_database",
            json!({ "id": db, "sorts": [{ "property": "Points", "direction": "desc" }] }),
        )
        .await
        .unwrap();
        assert_eq!(rows["rows"][0]["title"], "B");
        let status = schema["properties"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["name"] == "Status")
            .unwrap()["id"]
            .clone();
        assert_eq!(
            rows["rows"][0]["values"][status.as_str().unwrap()],
            "Not started",
            "a new row's status starts at the first to-do option"
        );
        let double = schema["properties"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["name"] == "Double")
            .unwrap()["id"]
            .clone();
        assert_eq!(
            rows["rows"][0]["values"][double.as_str().unwrap()].as_f64(),
            Some(14.0)
        );

        run(&app, "update_property", json!({ "database": db, "property": "Tags", "options": [{ "name": "ex", "previous": "x" }, { "name": "y" }] })).await.unwrap();
        let rows = run(&app, "query_database", json!({ "id": db, "filters": [{ "property": "Tags", "op": "contains", "value": "ex" }] })).await.unwrap();
        assert_eq!(
            rows["rows"].as_array().unwrap().len(),
            1,
            "renaming an option renames its values"
        );

        let view = run(&app, "add_view", json!({ "database": db, "type": "board" }))
            .await
            .unwrap();
        let schema = run(&app, "get_database", json!({ "id": db }))
            .await
            .unwrap();
        let board = schema["views"]
            .as_array()
            .unwrap()
            .iter()
            .find(|v| v["id"] == view["id"])
            .unwrap()
            .clone();
        assert!(
            board["config"]["group_by"].is_string(),
            "a board groups by status"
        );

        let copy = run(&app, "duplicate", json!({ "id": db })).await.unwrap();
        let copied = run(&app, "query_database", json!({ "id": copy["id"] }))
            .await
            .unwrap();
        assert_eq!(copied["rows"].as_array().unwrap().len(), 2);
        let points = copied["properties"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["name"] == "Points")
            .unwrap()["id"]
            .clone();
        assert_eq!(
            copied["rows"][0]["values"][points.as_str().unwrap()].as_f64(),
            Some(3.0),
            "cells follow the copied properties"
        );
    }

    #[tokio::test]
    async fn it_ships_a_board_section_and_takes_the_agents_return() {
        use crate::model::members::Kind;
        let app = app().await;
        let jack = app.add_member("Jack", Kind::Person, None).await.unwrap();
        let agent = app
            .add_member("Jack's agent", Kind::Agent, Some(&jack.id))
            .await
            .unwrap();
        run(&app, "create_page", json!({ "id": "spacemd", "title": "SPACE.md", "content": "The line sits **under** the space." }))
            .await
            .unwrap();
        let board = run(
            &app,
            "create_page",
            json!({ "title": "Tonk line", "layout": "board" }),
        )
        .await
        .unwrap();
        let board = board["id"].as_str().unwrap().to_string();
        as_member(&app, &jack.id, "add_to_board", json!({ "id": board, "items": [
            { "id": "spec", "section": "Spec", "items": [
                { "id": "goal", "text": "Draw the line under the space." },
                { "id": "doc", "target": "spacemd", "right_of": "goal" },
            ] },
            { "id": "open", "section": "Open", "right_of": "spec", "items": [{ "id": "q-desktop", "text": "Desktop too?" }] },
            { "id": "far", "text": "Unrelated", "below": "open" },
        ] }))
        .await;

        // Only a section with something in it can be shipped.
        for spec in ["goal", "nope"] {
            assert!(
                as_member_result(
                    &app,
                    &jack.id,
                    "ship",
                    json!({ "board": board, "spec": spec })
                )
                .await
                .is_err(),
                "{spec}"
            );
        }
        let shipped = as_member(
            &app,
            &jack.id,
            "ship",
            json!({ "board": board, "spec": "spec", "note": "browser only" }),
        )
        .await;
        let handoff = shipped["id"].as_str().unwrap().to_string();
        assert!(shipped["prompt"].as_str().unwrap().contains(&handoff));

        // The agent reads the spec first, cards resolved, then the rest nearest first.
        let got = run(&app, "get_handoff", json!({ "id": handoff }))
            .await
            .unwrap();
        assert_eq!(got["handoff"]["status"], "shipped");
        assert_eq!(got["handoff"]["shipped_by"]["name"], "Jack");
        assert_eq!(got["handoff"]["note"], "browser only");
        assert_eq!(got["changed_since_ship"], false);
        let spec: Vec<_> = got["spec"]["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|i| i["id"].clone())
            .collect();
        assert_eq!(spec, [json!("goal"), json!("doc")]);
        let doc = &got["spec"]["items"][1]["card"];
        assert_eq!(doc["title"], "SPACE.md");
        assert!(
            doc["markdown"].as_str().unwrap().contains("**under**"),
            "{doc}"
        );
        let context: Vec<_> = got["context"]
            .as_array()
            .unwrap()
            .iter()
            .map(|i| i["id"].clone())
            .collect();
        assert_eq!(context, [json!("open"), json!("q-desktop"), json!("far")]);

        // The board moves on; the handoff says so.
        as_member(
            &app,
            &jack.id,
            "add_to_board",
            json!({ "id": board, "items": [{ "text": "late thought", "below": "far" }] }),
        )
        .await;
        let got = run(&app, "get_handoff", json!({ "id": handoff }))
            .await
            .unwrap();
        assert_eq!(got["changed_since_ship"], true);

        let back = as_member(&app, &agent.id, "submit_return", json!({
            "id": handoff, "summary": "Line drawn; FABB gone in a browser.",
            "links": ["[PR](https://example.com/pr/1)"], "needs_team": ["Pick where share goes"],
        }))
        .await;
        let section = back["return_section"].as_str().unwrap().to_string();
        let items = run(&app, "get_board", json!({ "id": board }))
            .await
            .unwrap()["items"]
            .clone();
        let section_item = items
            .as_array()
            .unwrap()
            .iter()
            .find(|i| i["id"] == section)
            .unwrap();
        assert_eq!(section_item["text"], "Return from Jack's agent");
        assert_eq!(section_item["anchor"]["to"], "spec");
        assert_eq!(
            items
                .as_array()
                .unwrap()
                .iter()
                .filter(|i| i["parent"] == section)
                .count(),
            3,
            "summary, links and one thing for the team"
        );
        let page = app.get_page(&board, true).await.unwrap();
        let listed = &page["handoffs"][0];
        assert_eq!(listed["status"], "returned");
        assert_eq!(listed["returned_by"]["name"], "Jack's agent");
        assert!(
            as_member_result(
                &app,
                &agent.id,
                "submit_return",
                json!({ "id": handoff, "summary": "again" })
            )
            .await
            .is_err(),
            "a handoff returns once"
        );
        run(&app, "close_handoff", json!({ "id": handoff }))
            .await
            .unwrap();
        let got = run(&app, "get_handoff", json!({ "id": handoff }))
            .await
            .unwrap();
        assert_eq!(got["handoff"]["status"], "closed");
    }

    #[tokio::test]
    async fn it_keeps_board_items_as_searchable_corpus_data() {
        use crate::model::members::Kind;
        let app = app().await;
        let ada = app.add_member("Ada", Kind::Person, None).await.unwrap();
        run(
            &app,
            "create_page",
            json!({ "id": "brief", "title": "Invite brief", "content": "Never merge silently." }),
        )
        .await
        .unwrap();
        let board = run(
            &app,
            "create_page",
            json!({ "title": "Triage", "layout": "board" }),
        )
        .await
        .unwrap();
        let board = board["id"].as_str().unwrap().to_string();

        let added = as_member(
            &app,
            &ada.id,
            "add_to_board",
            json!({ "id": board, "items": [
                { "id": "open", "section": "Open", "items": [{ "id": "card1", "target": "brief" }] },
                { "id": "note1", "text": "ask **before** merging", "below": "open" },
                { "stamp": "\u{2b50}", "on": "card1" },
            ] }),
        )
        .await;
        assert_eq!(added["ids"].as_array().unwrap().len(), 4);

        let got = run(&app, "get_board", json!({ "id": board }))
            .await
            .unwrap();
        let items = got["items"].as_array().unwrap();
        assert_eq!(items.len(), 4);
        let stamp = items.iter().find(|i| i["kind"] == "stamp").unwrap();
        assert_eq!(stamp["parent"], "card1");
        assert_eq!(stamp["author_name"], "Ada", "a stamp names who placed it");
        let card = items.iter().find(|i| i["id"] == "card1").unwrap();
        assert_eq!(card["parent"], "open");

        let page = run(&app, "get_page", json!({ "id": board })).await.unwrap();
        assert_eq!(page["layout"], "board");
        assert!(page["blocks"].as_array().unwrap().is_empty());
        let card = page["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|i| i["id"] == "card1")
            .unwrap();
        assert_eq!(card["target_title"], "Invite brief");

        let hits = run(&app, "search", json!({ "query": "before merging" }))
            .await
            .unwrap();
        assert_eq!(
            hits[0]["id"],
            board.as_str(),
            "a note's text finds its board"
        );
        let tree = run(&app, "get_workspace", json!({}))
            .await
            .unwrap()
            .to_string();
        assert!(tree.contains(r#""layout":"board""#), "{tree}");

        run(
            &app,
            "update_board",
            json!({ "id": board, "updates": [{ "id": "note1", "text": "ask first" }], "remove": ["open"] }),
        )
        .await
        .unwrap();
        let got = run(&app, "get_board", json!({ "id": board }))
            .await
            .unwrap();
        let items = got["items"].as_array().unwrap();
        assert_eq!(
            items.len(),
            1,
            "removing a section removes its cards and their stamps"
        );
        assert_eq!(items[0]["text"], "ask first");

        assert!(
            run(
                &app,
                "add_to_board",
                json!({ "id": board, "items": [{ "target": "missing" }] })
            )
            .await
            .is_err(),
            "a card needs a corpus item to show"
        );
        let err = run(&app, "get_board", json!({ "id": "brief" }))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("not a board"), "{err}");
    }

    #[tokio::test]
    async fn it_keeps_board_versions_and_restores_them() {
        let app = app().await;
        let board = run(
            &app,
            "create_page",
            json!({ "title": "Plan", "layout": "board" }),
        )
        .await
        .unwrap();
        let board = board["id"].as_str().unwrap().to_string();
        run(
            &app,
            "add_to_board",
            json!({ "id": board, "items": [{ "id": "first", "text": "one" }, { "id": "second", "text": "two", "below": "first" }] }),
        )
        .await
        .unwrap();
        run(
            &app,
            "update_board",
            json!({ "id": board, "updates": [{ "id": "first", "text": "one, edited" }], "remove": ["second"] }),
        )
        .await
        .unwrap();

        let list = run(&app, "page_history", json!({ "id": board }))
            .await
            .unwrap();
        let versions = list["versions"].as_array().unwrap();
        assert!(versions.len() >= 2, "{list}");
        let latest = versions[0]["revision"].as_str().unwrap();
        let earlier = versions[1]["revision"].as_str().unwrap();
        let old = run(
            &app,
            "page_history",
            json!({ "id": board, "revision": earlier }),
        )
        .await
        .unwrap();
        let texts: Vec<&str> = old["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|i| i["text"].as_str().unwrap())
            .collect();
        assert_eq!(
            texts,
            ["one", "two"],
            "a version is the board's items as they were"
        );

        run(
            &app,
            "restore_page_version",
            json!({ "id": board, "revision": earlier, "expected_revision": latest }),
        )
        .await
        .unwrap();
        let now = run(&app, "get_board", json!({ "id": board }))
            .await
            .unwrap();
        let mut texts: Vec<&str> = now["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|i| i["text"].as_str().unwrap())
            .collect();
        texts.sort();
        assert_eq!(
            texts,
            ["one", "two"],
            "restoring brings the removed item back and undoes the edit"
        );
    }

    async fn as_member(app: &App, member: &str, name: &str, args: Json) -> Json {
        crate::store::AUTHOR
            .scope(member.to_string(), run(app, name, args))
            .await
            .unwrap()
    }

    async fn as_member_result(app: &App, member: &str, name: &str, args: Json) -> Result<Json> {
        crate::store::AUTHOR
            .scope(member.to_string(), run(app, name, args))
            .await
    }

    #[tokio::test]
    async fn it_attributes_each_version_to_the_member_who_made_it() {
        use crate::model::members::Kind;
        let app = app().await;
        let ada = app.add_member("Ada", Kind::Person, None).await.unwrap();
        let bot = app
            .add_member("Ada's agent", Kind::Agent, Some(&ada.id))
            .await
            .unwrap();
        let page = as_member(&app, &ada.id, "create_page", json!({ "title": "Plan" })).await;
        let id = page["id"].as_str().unwrap().to_string();
        // Alternate writers, so a history replayed out of commit order
        // (members' origins interleave in the tree) cannot pass by chance.
        for (who, title) in [
            (&bot.id, "Plan 2"),
            (&ada.id, "Plan 3"),
            (&bot.id, "Plan 4"),
        ] {
            as_member(
                &app,
                who,
                "update_page",
                json!({ "id": id, "title": title }),
            )
            .await;
        }

        let history = run(&app, "page_history", json!({ "id": id }))
            .await
            .unwrap();
        let authors: Vec<&str> = history["versions"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v["author"]["name"].as_str().unwrap_or("?"))
            .collect();
        assert_eq!(authors, vec!["Ada's agent", "Ada", "Ada's agent", "Ada"]);

        let members = run(&app, "list_members", json!({})).await.unwrap();
        let agent = members["members"]
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["kind"] == "agent")
            .unwrap();
        assert_eq!(agent["owner_name"], "Ada");
        assert_ne!(
            members["members"][0]["key"], agent["key"],
            "each member writes with its own key"
        );
    }

    #[tokio::test]
    async fn it_keeps_a_removed_members_changes_attributed_but_refuses_it() {
        use crate::model::members::Kind;
        let app = app().await;
        let ada = app.add_member("Ada", Kind::Person, None).await.unwrap();
        let page = as_member(&app, &ada.id, "create_page", json!({ "title": "Kept" })).await;
        app.remove_member(&ada.id).await.unwrap();
        assert!(app.member(&ada.id).await.unwrap().is_none());
        let history = run(&app, "page_history", json!({ "id": page["id"] }))
            .await
            .unwrap();
        assert_eq!(history["versions"][0]["author"]["name"], "Ada");
    }

    /// Two members typing in one paragraph, each save naming the version it
    /// was typed on: `saves` are (member, text) in order, each typed on the
    /// answer before it.
    async fn type_in_turn(app: &App, saves: &[(&str, &str)]) -> String {
        run(app, "create_page", json!({"id":"doc","title":"Doc","blocks":[{"id":"para","type":"paragraph","text":"The quick brown fox"}]}))
            .await
            .unwrap();
        let page = run(app, "get_page", json!({"id":"doc"})).await.unwrap();
        let mut heads = page["blocks"][0]["heads"].clone();
        for (who, text) in saves {
            let answer = as_member(
                app,
                who,
                "update_block",
                json!({"id":"para","text":text,"base":heads}),
            )
            .await;
            heads = answer["merged_heads"]
                .as_str()
                .map_or(answer["heads"].clone(), |h| json!(h));
        }
        text_of(app).await
    }

    async fn text_of(app: &App) -> String {
        let page = run(app, "get_page", json!({"id":"doc"})).await.unwrap();
        page["blocks"][0]["text"].as_str().unwrap().to_owned()
    }

    #[tokio::test]
    async fn it_undoes_and_redoes_a_members_typing_keeping_anothers() {
        use crate::model::members::Kind;
        let app = app().await;
        let ada = app.add_member("Ada", Kind::Person, None).await.unwrap();
        let bot = app
            .add_member("Bot", Kind::Agent, Some(&ada.id))
            .await
            .unwrap();
        let typed = type_in_turn(
            &app,
            &[
                (&ada.id, "The quick brown fox jumped"),
                (&bot.id, "Then the quick brown fox jumped"),
            ],
        )
        .await;
        assert_eq!(typed, "Then the quick brown fox jumped");

        as_member(&app, &ada.id, "undo", json!({})).await;
        assert_eq!(
            text_of(&app).await,
            "Then the quick brown fox",
            "only Ada's word goes"
        );
        as_member(&app, &ada.id, "redo", json!({})).await;
        assert_eq!(text_of(&app).await, "Then the quick brown fox jumped");
        // Typing after the redo, then undoing again, still keeps the agent's.
        as_member(&app, &ada.id, "undo", json!({})).await;
        assert_eq!(text_of(&app).await, "Then the quick brown fox");
    }

    #[tokio::test]
    async fn it_keeps_typing_this_writer_had_not_seen_in_a_paragraph_it_joins() {
        let app = app().await;
        run(
            &app,
            "create_page",
            json!({"id":"doc","title":"Doc","blocks":[
            {"id":"one","type":"paragraph","text":"Hello "},
            {"id":"two","type":"paragraph","text":"world"}]}),
        )
        .await
        .unwrap();
        let page = run(&app, "get_page", json!({"id":"doc"})).await.unwrap();
        let (one, two) = (&page["blocks"][0]["heads"], &page["blocks"][1]["heads"]);
        // Another writer types in the second paragraph...
        run(
            &app,
            "update_block",
            json!({"id":"two","text":"brave world","base":two}),
        )
        .await
        .unwrap();
        // ...while this one, not having seen it, joins it onto the first.
        let joined = run(
            &app,
            "batch",
            json!({"commands":[
            {"command":"update_block","args":{"id":"one","text":"Hello world","base":one,
                "join":{"id":"two","text":"world"}}},
            {"command":"delete_blocks","args":{"ids":["two"]}}]}),
        )
        .await
        .unwrap();
        let page = run(&app, "get_page", json!({"id":"doc"})).await.unwrap();
        assert_eq!(page["blocks"].as_array().unwrap().len(), 1);
        assert_eq!(page["blocks"][0]["text"], "Hello brave world");
        // The joining writer is shown it, at the version it is.
        let answer = &joined["results"][0];
        assert_eq!(answer["text"], "Hello brave world");
        assert_eq!(answer["merged_heads"], page["blocks"][0]["heads"]);
    }

    #[tokio::test]
    async fn it_keeps_typing_in_the_half_of_a_paragraph_a_split_moves() {
        let app = app().await;
        run(
            &app,
            "create_page",
            json!({"id":"doc","title":"Doc","blocks":[
            {"id":"one","type":"paragraph","text":"Hello world"}]}),
        )
        .await
        .unwrap();
        let page = run(&app, "get_page", json!({"id":"doc"})).await.unwrap();
        let heads = &page["blocks"][0]["heads"];
        // Another writer types in the second half...
        run(
            &app,
            "update_block",
            json!({"id":"one","text":"Hello world!","base":heads}),
        )
        .await
        .unwrap();
        // ...while this one, not having seen it, splits before "world".
        run(
            &app,
            "batch",
            json!({"commands":[
            {"command":"update_block","args":{"id":"one","text":"Hello ","base":heads}},
            {"command":"insert_blocks","args":{"parent":"doc","after":"one",
                "blocks":[{"id":"two","type":"paragraph","text":"world"}]}}]}),
        )
        .await
        .unwrap();
        let page = run(&app, "get_page", json!({"id":"doc"})).await.unwrap();
        let texts: Vec<&str> = page["blocks"]
            .as_array()
            .unwrap()
            .iter()
            .map(|b| b["text"].as_str().unwrap())
            .collect();
        // Nothing is lost, but the other writer's "!" stays with the first
        // half: the split moves the text this writer saw.
        assert_eq!(texts, ["Hello !", "world"]);
    }

    #[tokio::test]
    async fn it_undoes_a_burst_of_typing_around_anothers_edit() {
        use crate::model::members::Kind;
        let app = app().await;
        let ada = app.add_member("Ada", Kind::Person, None).await.unwrap();
        let bot = app
            .add_member("Bot", Kind::Agent, Some(&ada.id))
            .await
            .unwrap();
        // Ada's two saves come within seconds, so they undo as one step.
        let typed = type_in_turn(
            &app,
            &[
                (&ada.id, "The quick brown fox jumped"),
                (&bot.id, "Then the quick brown fox jumped"),
                (&ada.id, "Then the quick brown fox jumped over"),
            ],
        )
        .await;
        assert_eq!(typed, "Then the quick brown fox jumped over");
        as_member(&app, &ada.id, "undo", json!({})).await;
        assert_eq!(text_of(&app).await, "Then the quick brown fox");
        let nothing = as_member(&app, &ada.id, "undo", json!({})).await;
        assert_eq!(nothing["undone"], false, "the burst was one step");
    }

    #[tokio::test]
    async fn it_undoes_only_the_members_own_changes() {
        use crate::model::members::Kind;
        let app = app().await;
        let ada = app.add_member("Ada", Kind::Person, None).await.unwrap();
        let bot = app
            .add_member("Ada's agent", Kind::Agent, Some(&ada.id))
            .await
            .unwrap();
        let page = run(&app, "create_page", json!({ "title": "Draft" }))
            .await
            .unwrap();
        let id = page["id"].as_str().unwrap().to_string();
        as_member(
            &app,
            &ada.id,
            "update_page",
            json!({ "id": id, "title": "Ada's draft" }),
        )
        .await;
        as_member(
            &app,
            &bot.id,
            "update_page",
            json!({ "id": id, "icon": "🤖" }),
        )
        .await;

        let undone = as_member(&app, &ada.id, "undo", json!({})).await;
        assert_eq!(undone["undone"], true);
        let read = run(&app, "get_page", json!({ "id": id })).await.unwrap();
        assert_eq!(read["title"], "Draft", "Ada's rename is undone");
        assert_eq!(read["icon"], "🤖", "her agent's change is not");

        let nothing = as_member(&app, &ada.id, "undo", json!({})).await;
        assert_eq!(nothing["undone"], false, "Ada has nothing else to undo");
        as_member(&app, &bot.id, "undo", json!({})).await;
        let read = run(&app, "get_page", json!({ "id": id })).await.unwrap();
        assert!(
            read["icon"].is_null() || read["icon"] == "",
            "the agent undoes its own"
        );
    }
}
