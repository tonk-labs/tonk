# tonk-display

`<tonk-display>` shows a view of a branch: of one entity, or of a whole concept. The worker draws the view and keeps it current; the element puts on the page what the worker says and sends back what a person does.

```html
<!-- one entity, its `ui` view -->
<tonk-display model="app.todo/title" entity="todo:1"></tonk-display>

<!-- every one of them, the `directory` view -->
<tonk-display model="app.todo/title"></tonk-display>

<!-- a view by its name -->
<tonk-display model="app.todo/title" view="board"></tonk-display>
```

## Attributes

- `model`: the relation of the concept, by its full name. Required.
- `entity`: the entity to show. Without it the display shows the concept's directory.
- `view`: the name of the view. Without it: `ui` with an entity, `directory` without.
- `with`: the branch, `main@did:key:…`. Without it, the one of the display or page around it.

A view is stored under a relation built from both names: `ui` of `app.todo/title` is `app.todo.title.view/ui`. `tonk help views` says how one is written.

A change of `model`, `entity`, `view` or `with` asks for the new view. What stood there stays, inert, until the new one answers.

## How a view gets on the page

1. The element posts `/view` with the model, the view and the entity, and holds the stream that comes back.
2. The worker finds the view, draws it and sends operations: make this element, set that text. After each change of the branch it sends those that differ. The element applies them under one `<tonk-view>` child (`drawing.rs`, with `dialog-html`'s applier).
3. A handler, `{:onclick (:todo/finish! {:item ?this})}`, stands on the page as a number. When it fires, the element posts that number to `/view/fired` with what the handler reads of the event. The worker builds the command from the row as it stands.

The element reads no view and no fact. A nested `<tonk-display>` is an element like any other in the operations, and opens a stream of its own. Within one branch a view takes another one in as a value instead: `(?view = …)`.

## What stands while there is nothing to draw

The element says how it stands in `data-state`, which the styles go by: `loading`, `ready`, `empty`, `no-model`, `no-view`, `no-entity`, `offline` and others (`state.rs`). A child with `slot="<state>"` is shown while that state holds:

```html
<tonk-display model="app.todo/title">
  <p slot="empty">Nothing to do.</p>
</tonk-display>
```

Without a slot, a state in which something is missing is said by a short notice, and `no-view` by the entity's facts as notation. `<tonk-fallback>` does the same from inside a view: it hides itself unless the display around it is `empty`.

An edit that wasn't saved, or may not have been, is told in two attributes, which `tonk-ui`'s styles show:

- `data-refused` on the form it was made in, or else on the display, says what became of it, until the person does something more.
- `data-unsaved` on a field keeps its text and marks it, until the worker says that it holds that text or the person sends it again.

A view's author can have a form close once it is saved: `data-close-dialog` closes the nearest `<wa-dialog>`, and `data-close-radio="<id>"` checks the radio with that id and empties the form. One that is refused stays open.

## Custom elements of a space

A space may define elements of its own. `assets/element-runtime.js` announces a tag that nothing has registered, and `registry.rs` answers: it follows the name `id:<tag>` to an entity, and that entity's methods, getters, setters and attributes, and registers what they say. Both are followed, so a definition that comes later or changes reaches the elements already on the page.

## Inspecting a page

`<tonk-introspect>` is an overlay. Run `inspect` from the command palette (Cmd/Ctrl+K): every display on the page is outlined and tagged with the model it shows. Rest the pointer on one for 300 ms to observe it, click to keep it, click again to let it go; `done` stops picking.

What it says of a display today is what the element itself names: the model, the view, one entity or a directory. Which value filled which place, and what a handler sends, is not in the operations the page gets, so those parts of the overlay are empty until the worker says it (`introspect/registry.rs`).

While a display is tracked, the whole of it becomes the pin target: a
transparent surface covers it and a click anywhere pins. Because that surface
is the overlay's own, the click never reaches the page — so no gesture has to
be taken from your app or swallowed, and there is nothing small to aim at. The
`pin` button in the corner is only its label. Hit-testing sees through the
surface, so a display nested inside a tracked one is still reachable.

The panel places itself in the corner furthest from what you are observing, and
can be dragged by its header.

It does nothing until asked — one `mousemove` listener that sees nothing is
being picked and returns, plus a bool read on the renderer's change path. It
reads no gesture off the page. Remove the element to opt out entirely.

`inspect` is a command like the bar's own acts: its handler cannot open
anything, so it records the request on the asking tab's site, and the overlay
hears it there. Only the frame whose site that is hears it — the bar's frame,
in a space — so it relays a pick down the frame tree, the way the theme signal
travels. Each frame answers only for displays a reader can see, so the frame
holding the page's content picks and the frames around it stay out of the way.

The inspector also opens on anything marked `data-fabb-selected` — the
attribute the FAB's selector stamps on what it is dropped on. The chrome marks,
the page draws; neither crate needs to know about the other.

## Modules

- [`element`](src/element.rs): `<tonk-display>`, what it asks for and how it stands.
- [`drawing`](src/drawing.rs): applies the worker's operations and sends events back, one at a time.
- [`saving`](src/saving.rs): what becomes of an edit that wasn't saved.
- [`state`](src/state.rs): the states, their slots and notices.
- [`registry`](src/registry.rs), [`element_query`](src/element_query.rs), [`element_source`](src/element_source.rs): a space's own elements.
- [`upload`](src/upload.rs): `<tonk-upload>`.
- [`notation`](src/notation.rs), [`notation_format`](src/notation_format.rs), [`notation_tokens`](src/notation_tokens.rs): `<tonk-notation>`, facts written as notation, in colour.
- [`introspect`](src/introspect.rs): the overlay.
