# Design: the drafting table's canvas

**Problem it serves.** The drafting table cannot be hosted as it is: tldraw
without a key hides itself on any HTTPS hostname (H6). Replacing it reopens
what the table is for. Jack (2026-12-08): agents should be able to make
high-fidelity mocks on it, so the canvas should be one agents work in well.
Mocks were set aside until the end-to-end flow is proven (Jack, earlier the
same day); read together, the canvas chosen now must not block mocks later,
and the first slice still needs notes, cards and frames, not mocks.

Claim ids refer to the [claims ledger](claims.md).

| Decision: what the drafting table is drawn with | | | | | |
|---|---|---|---|---|---|
| criterion \ approach | **tldraw, licensed**: today's table with a licence key for the hosted name | **Excalidraw + HTML frames**: an MIT whiteboard for notes, arrows and frames; mocks as embedded elements rendered by our sandboxed canvas runtime | **Our own HTML board**: a pan/zoom surface where every item is HTML, notes included, on the canvas runtime and kit the clone already has | **Penpot**: a self-hosted open-source design tool beside the workspace, driven by its MCP server | **Figma or Paper**: the team's design tool beside the workspace, driven by its MCP server |
| works on the hosted HTTPS name | 🟡 a free 100-day trial key covers the test; after it, a paid licence (F18) | 🟢 MIT (F15) | 🟢 our code | 🟢 MPL-2.0, self-hosted (F16) | 🟢 their hosting |
| agents make high-fidelity mocks | 🟡 tldraw shapes are drawings; a mock would be a custom shape holding HTML | 🟢 a mock is an HTML document, the medium agents write best (H10); Excalidraw can hand an embedded element's rendering to the host (`renderEmbeddable`, F15) | 🟢 a mock is an HTML document (H10); every item is one | 🟢 a design tool; agents drive it through a few MCP tools (F16) | 🟢 Paper renders HTML and CSS and exports JSX (F17); 🟡 Figma's canvas is not HTML (H10) |
| how an agent writes to it | JSON records it must get exactly right (the hand-written note that failed, before `add_to_table`) | Excalidraw element JSON for notes and arrows (`convertToExcalidrawElements` builds them from a skeleton); HTML for mocks | HTML for everything; one write path | Penpot's MCP tools | their MCP tools; Paper's runs inside its desktop app (F17) |
| human sense-making (notes, arrows, frames, clustering), as FigJam does it | 🟢 today's, tested | 🟢 a mature whiteboard | 🔴 every interaction built by us: selection, move, resize, arrows, text editing, undo; the part tldraw took weeks to get right is the part we would redo | 🟡 a design tool, not a whiteboard | 🟡 FigJam for Figma; Paper is a design canvas |
| the table stays workspace data: searchable, attributed per member, versioned (use cases 2, 5, 7) | 🟢 today | 🟢 elements stored as child entities, as tldraw records are now | 🟢 the same | 🔴 lives in Penpot's database; the workspace can only link to it | 🔴 lives in Figma's or Paper's cloud; the workspace can only link to it |
| a component library for mocks | none | the existing `nd-canvas` kit, inside each frame | the existing `nd-canvas` kit | Penpot's libraries, inside Penpot | 🟢 the team's Figma libraries; ? Paper's |
| embedding in the workspace | today | 🟢 an npm package (F15) | today's canvas runtime | ? no embedding of the editor found | 🔴 Figma embeds are view-only (F14); ? Paper has no embed found (F17) |
| what is rebuilt | the licence | the table client (`table/src/main.jsx`), its record mapping, `add_to_table`, and history's table view | the table client from scratch, and the board interactions | a link from a table to a Penpot file; nothing in the workspace | a link from a table to a design file |

Signs to raise: the two "beside the workspace" columns fail the same row,
because the table stops being workspace data, which is what makes a
handoff by link possible at all; that row may be the whole decision.
"Our own HTML board" is green where the agent writes and red where people
work; "Excalidraw + HTML frames" is the contrast built from it.

**Decided for this test** (Jack, 2026-12-08): tldraw, built with
`NODE_ENV=development` (`npm run build:test` in `notion-dialog/table/`);
checked locally: the table renders, no licence gate, no request to tldraw.
The reasoning below stays as it was.

**For this test only.** tldraw with a trial key (F18) lets the end-to-end
flow be tested now with nothing rebuilt, and leaves the canvas decision for
mocks open. It spends the company's one trial, and the trial reports the
deployment URL to tldraw. tldraw documents a build with `NODE_ENV` other than
`production` as development, where no key is needed (F20); whether this
test is a use the licence allows that way is Jack's call. Patching or
removing the check is not an option.

**Answered** (Jack, 2026-12-08): the table is first a place where the team
makes sense of material together, and that is what is tested now; later it
must hold high-fidelity mocks, as Figma or Paper do. So the direction is a
whiteboard that can hold HTML frames, not our own HTML board. tldraw stays
for this test. Which whiteboard holds mocks (tldraw with a custom HTML shape
and a licence, or Excalidraw with frames rendered by our canvas runtime) is
decided when mocks are built.

**Revisited** (Jack, 2026-12-08, after the stand-up demo). Two things
changed the reading. The backup run (F21) is the first evidence of how an
agent writes to the table: it bypassed `add_to_table`, wrote tldraw's
records itself, and its notes overflowed, because only the browser knows
how big tldraw text is. And Jack named what people do on the table (O5):
notes, text, cards from the corpus, stamps, sections and groups; no arrows,
no freehand. The red cell under "Our own HTML board" was the whole
whiteboard; O5 is a much smaller set, all of which is placing and grouping
HTML boxes. Mocks (Paper's job) are HTML in every column that can hold them.

**Direction, pending the spike:** our own HTML board. Every item is a
workspace block with a position and a width; the browser lays it out.
Notes and text are ordinary blocks (markdown, mentions, tables); cards show
a corpus item; stamps are small blocks on or beside an item; sections are
blocks whose children are the items inside them; mocks are HTML frames on
the sandboxed canvas runtime (F19). The spike tests H11 (agents) and H12
(cost) next to the tldraw table, on the same material, before tldraw is
removed.
