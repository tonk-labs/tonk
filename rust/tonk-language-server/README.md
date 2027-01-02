# tonk-language-server

A transport-agnostic Language Server Protocol (LSP) implementation for Dialog notation.

This crate sits between dialog's own checker (`dialog-notation`) and whatever runtime hosts the server, today the in-browser service worker behind CodeMirror. It owns the JSON-RPC envelope, per-document text, capability negotiation and a server-push channel, and it answers diagnostics, completion and hover against the live branch a document belongs to. It has no `tokio` and no I/O of its own. Hosts pump bytes through [`Server::handle_message`] and drain server-initiated notifications with [`Server::take_outbound`].

## LSP features

Capabilities advertised from `initialize` (see `server_capabilities`):

- **Text document sync**: `FULL`. Every `didChange` carries the whole buffer; the server replaces the stored text.
- **Push diagnostics**: the server emits `textDocument/publishDiagnostics` on every open/change. The pull-diagnostic capability is intentionally not advertised.
- **Completion**: triggered on `(` (a form), `:` (a relation or a member) and `?` (a variable), and as a word is typed.
- **Hover**: `Simple(true)`. A relation as its concept is written, with the comment above it; a member of a record; a form, constraint or formula of dialog's own.
- **Position encoding**: UTF-16, the LSP default and what `@codemirror/lsp-client` sends.

Methods handled (see `Server::handle_request` / `handle_notification`):

- Lifecycle: `initialize`, `initialized`, `shutdown`, `exit`.
- Documents: `textDocument/didOpen`, `textDocument/didChange`, `textDocument/didClose`.
- Requests: `textDocument/completion`, `textDocument/hover`.
- Server-pushed: `textDocument/publishDiagnostics`.

The JSON-RPC 2.0 envelope (`Request` / `Notification` / `Response`, reserved error codes) is modeled in `jsonrpc.rs`, since `lsp-types` covers each method's `params` and `result` but not the framing.

## Diagnostics

Every open and change is checked by `dialog_notation::check_forms_on`, against the branch the host opened: form by form, so one that does not stand hides nothing of the forms beside it. What it refuses is an error and what it warns of a warning, each at dialog's own place for it, its columns turned from characters to the UTF-16 units the protocol counts.

A `publishDiagnostics` frame is sent each time, an empty list included, so clients learn an error was resolved. It echoes the document's version, so `@codemirror/lsp-client` can drop a stale frame.

With no branch, a name the document does not declare is not said to be missing. A branch that cannot be read is said as a warning, beside what the reader alone refuses.

## Completion and hover

Both read what the cursor is in off the words and brackets of the text (`cursor.rs`), since a form being typed mostly does not close yet. Relations are the concepts the branch holds and those the document declares (`names.rs`). Forms, constraints, formulas and types are dialog's own (`words.rs`); a test checks every example shown.

Each completion says the range it replaces. The client takes a word to end at a `/` or a `:`, and would keep `:todo/` before a taken `:todo/title`.

## The host seam

The language server never knows how a branch is opened. It defines the port; the host implements it. Per request the server parses the document URI (`tonk-buffer:///<repo>/<branch>/…`) to `(repo, branch)` and calls [`EnvProvider::open`], which returns an [`Opened`]: the branch, and what it is read through, held for the request.

[`NoEnv`] is the no-host provider (`open` always returns `None`): the server then knows only the document's own declarations.

## Hosting

The server is `!Sync` and meant to live behind whatever lock the host provides (`Rc<RefCell<…>>` in single-threaded wasm, `Arc<Mutex<…>>` in a tokio host). The browser service worker dispatches a single `axum` handler that calls [`Server::handle_message`], serializes the reply, and forwards drained outbound notifications over its push channel.
