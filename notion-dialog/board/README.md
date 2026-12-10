# notion-board

A board for notion-dialog: notes, text, cards of corpus items, stamps,
sections and HTML frames (mocks) on a pan-and-zoom surface. Every item is
HTML laid out by the browser, so text always fits its box.

- `src/lib.rs`: the model and its rules. `add` and `update` turn an
  `add_to_board` / `update_board` request into changes against the board's
  items; `commands` gives their descriptions and schemas for a host's
  catalog. No storage, no I/O.
- `web/board.js`, `web/board.css`: the client, `mountBoard(el, host)`. The
  host supplies the commands, live changes, card lookups and, optionally,
  inline markdown and frame rendering.
- `src/bin/board-demo.rs`: the board alone, in memory, for working on it
  without the workspace.

```sh
cargo run -p notion-board --features demo -- --port 4190
```

Writers that cannot measure text (agents, the server) place items relative
to others: `below`, `right_of`, `inside` a section. The browser resolves
those after measuring, and pushes an item placed that way down past anything
it would overlap. Items placed by hand keep their `x` and `y`.
