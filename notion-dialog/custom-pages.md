# Custom pages on Dialog

## Authoring a canvas

A canvas is a workspace code block. Its text is a self-contained HTML document with inline CSS and JavaScript. Make one from a code block's language picker, or give an agent the page ID and ask it to create one with `insert_blocks`. Use `update_block` to revise its source. A page containing a single canvas expands to the available width and retains its title, comments, breadcrumbs and page ID. The same block can sit between ordinary paragraphs.

| Code block language | Guest API |
| --- | --- |
| `dialog-canvas` | Local HTML and JavaScript, suitable for a simulation or game |
| `dialog-canvas:<database-id>` | Subscribe to the bound database's default view |
| `dialog-canvas:<database-id>:create` | Subscribe and create rows in that database |

`dialog.watch(callback)` delivers the latest successful snapshot and returns an unsubscribe function. Each snapshot has the HTTP `query_database` shape. Use `properties` to resolve property IDs, then read `row.values[property.id]`. MCP presents unambiguous property names to agents. `await dialog.createRow(title, values)` accepts property names or IDs and returns the created page ID in `result.id`. A rejected promise carries the validation error. The binding fixes the database. Locked or trashed host pages disable canvas writes.

## Runtime and sharing today

The frame runs in an opaque origin. The host gives it a private message port for its declared binding. On mount, workspace command events, and event-stream reconnection, the host reads the database through the existing query command. Row creation uses the normal command and undo path. The frame stays mounted across data refreshes when the containing block tree, comments and lock state are unchanged. Editing that tree can restart the frame. Durable state belongs in Dialog.

The server binds to loopback and opens a single repository. Members sign in: people by invite link, agents with a bearer token (see Settings > Members and Connect an agent), and each member writes with its own key, so version history names who made each change. Every member can change anything; there is no per-page authorization. A canvas binding describes what the host exposes to the frame. The existing API and MCP endpoints retain their own workspace-wide authority.

## Shared JavaScript queries and actions

Define a synchronous JavaScript function with `define_operation({database, name, kind, description, source})`. Include the expected arguments and return shape in the description. Saving compiles the source. Saving again replaces the definition, and workspace undo can revert the edit.

Use `list_operations` to inspect the saved contracts. Call `run_query` to read a result, `preview_action` to validate an effect, and `run_action` to commit it. Each call takes the database ID, operation name and arguments.

Bind named operations with `dialog-canvas:<database-id>:query=<name>:action=<name>`. Either binding is optional. The frame receives query results through `dialog.watch(callback)`, reads parameterized snapshots with `dialog.query(name, args)`, and invokes the bound action with `dialog.act(name, args)`.

| Inside a stored function | Meaning |
| --- | --- |
| `db.rows` | All live rows of the bound database, independent of view filters. Values use unambiguous property names, with IDs retained for duplicate names. |
| `db.properties` | Property IDs, types, names and options. |
| `db.facts(id)` | Reads a database or member row's stored Dialog attributes. Cell encodings follow the workspace schema. |
| `db.find(attribute, value)` | Uses a Dialog selector for an exact stored value and returns matching IDs within the database scope. Use `{entity: id}` for a reference, for example `db.find("notion.block/parent", {entity: databaseId})`. |
| `db.query(name, args)` | Evaluates another stored query from the same database within this invocation. |
| `return db.update(id, values)` or `return db.create(title, values)` | Requests one validated row mutation. Throw an Error to reject with an explanation. |

Each invocation gets a fresh QuickJS context with memory, stack and execution limits. Host functions expose scoped reads. A successful action makes one Dialog commit and one undo step. The server serializes its writes from guard evaluation through commit, including writes from the ordinary editor. Concurrent requests through the server therefore evaluate sequentially. A preview reserves no state.

The query input currently materializes all live rows. JavaScript joins execute in memory, and watched queries rerun on workspace events. Large trackers would benefit from pushing predicates into Dialog and using branch subscriptions to invalidate specific queries. Multi-row actions, independently authenticated teammates, and coordination with external writers remain future work.

### Canvas UI kit

Use ordinary HTML inside a body or wrapper with the `nd-canvas` class. The host supplies the styles inside the sandbox. Native buttons, text fields, selects, headings and focus indicators follow the workspace appearance. Author CSS can override them.

Use `nd-toolbar` for grouped controls, `nd-primary` for a primary button, `nd-card` for a panel, `nd-badge` for a tag and `nd-muted` for secondary text.

For custom layouts, use `--bg`, `--bg-sidebar`, `--bg-elevated`, `--bg-grouped`, `--text`, `--text-2`, `--border`, `--accent`, `--danger`, `--font` and `--mono`. Changing the workspace theme updates an open canvas while preserving its local state.

For a view embedded in a page, let the host provide the title, breadcrumb and sidebar. Put view switches and domain actions directly above the content. Inline canvases measure the kit root automatically. To measure a different element, mark it with `data-canvas-fit`. When one canvas is the page’s only substantive content, it automatically uses the available page width and host pane height and follows host resizes. Child-page links, linked database pages and empty paragraphs can appear before or after it. Adding prose or a second canvas gives the page a document layout. An explicitly full-width page also retains the tall layout for its leading canvas. For pop-ups, use a native `<dialog>` and call `showModal()` and `close()`. The runtime extends its backdrop across the workspace and keeps the frame mounted during resizing. Use an explicit block size for games or other fixed-size canvases.
