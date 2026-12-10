# Next exploration: the handoff loop

Source: prototype workshop, 2026-12-08 (Gavin, Eileen, Jack), followed by
design discussion the same day. Action item: Jack takes a first
implementation pass on the Notion clone so the team can test function and
feel.

## The bet

Agents are good at doing work and bad at knowing what is important. The team
decides what is important together, on a drafting table drawn from a shared
corpus. They mark it as the spec and ship it. The agent works alone until it
is done, then returns to the table with the result and anything the team
needs to act on.

```
sources ─backfill─▶ corpus ──reference──▶ drafting table ──ship──▶ agent
                    ▲                         ▲                    │
                    └──── promote ◀── return ─┴────────────────────┘
```

Agreed principles:

- Sense-making happens in the tool, in the open. Work delegated privately
  needs an output everyone understands before it starts.
- Use familiar primitives and patterns: documents, tables, a real canvas.
  Do not generate interfaces.
- Do not bet against the agents. Prescribe as little structure as possible,
  and add structure only when there is evidence it helps (see Experiments).
- Trust the agent to decide what is worth bringing back. Its return should
  be actionable for the team, not a session log.

## Assumptions, as decided

| Question | Decision |
|---|---|
| Where does sense-making happen? | In the tool. The corpus collects material from outside sources, starting with meeting transcripts saved as Markdown. For the test, the corpus is filled once by hand; ongoing sync is not part of the test. The drafting table replaces FigJam. |
| What does "handoff" mean? | The point where the agent works alone until it is done. Before that, the agent can be invited to the table for quick iterations: mockups and prototypes the team can see. A single Ship button finalises the table and hands it off. There is no approval step. |
| Whose agent runs the work? | A personal agent for testing, such as Jack's Claude Code. Running agents centrally is the long-term direction and is not needed now. |
| What comes back? | Anything: code, a document, a prototype, research. It returns to the drafting table (see Return). |
| Will the team read it? | Only if it is short and actionable. The agent decides what is worth surfacing. If nothing needs the team, nothing is surfaced. |
| What can the agent see? | The whole corpus. The table is where it starts and tells it what matters; it does not restrict access. People will leave things out or refer to them too loosely, so the agent must be able to look further. |
| Multiplayer presence? | Not needed for the first tests. |

## What the clone already covers

- **Corpus**: pages, databases with five view types, relations, comments,
  passage search (`search_passages` / `related_passages`), page versions
  and restore, and MCP over every command.
- **Canvas building blocks**: `dialog-canvas` blocks and stored
  queries/actions. These are useful for small embedded views, but they are
  not enough for a drafting table that matches FigJam.
- **Missing**: a real canvas, the ship step,
  the agent's entry point, the return, and presence (deferred).

## Slice 1

Goal: one real question goes through the loop from start to finish, on one
machine, with a personal agent.

1. **Backfill the corpus.** A one-off import fills the workspace with a
   large amount of real material: meeting transcripts in a *Meetings*
   database (one row per transcript, with date and attendees as properties),
   plus design docs, notes and other material. Either a throwaway script or
   an agent can do it over the existing MCP commands (`create_database`,
   `create_row`, `append_markdown`). Nothing has to keep it up to date, so
   it is not a product feature. The corpus only needs to be large enough
   that choosing what goes on the table is a real choice.
2. **Drafting table.** A new page type with its own sidebar section, built on
   an embedded tldraw canvas, not a canvas built from scratch. Check the
   tldraw SDK license before going beyond the prototype. On top of the plain
   canvas:
   - **Reference cards** that show a live corpus item (a page, a row, or a
     passage) and open it in place. Add them with "Put on table" from
     anywhere in the corpus or from search results.
   - **Inviting an agent**: the table has an ID and a link an agent can use
     over MCP to read the table, add sticky notes, and place prototype
     frames, which are `dialog-canvas` documents shown on the table.
   - The table is saved as Dialog data, so it is part of the corpus and can
     be searched.
3. **Ship.** Anyone can mark a region of the table as the spec and press
   **Ship**. Nobody else has to approve it. Shipping finalises the table and
   does three things:
   - takes a snapshot of the table, so review compares against what the
     agent saw;
   - creates a handoff record with a status: shipped → returned → closed;
   - produces one line to paste into a personal agent, for example: "Using
     the workspace MCP, read handoff `ho_…`, do the work, and return with
     `submit_return`."
4. **The agent's entry point.** A new command, `get_handoff(id)`, returns
   the spec region first. It then lists the other table contents in order
   of importance, as the table shows them, with corpus IDs the agent can
   follow. Access to the corpus is unrestricted. Every corpus item the agent
   reads that was not on the table is logged against the handoff. This log
   is only for observation (see Experiments).
5. **Return.** `submit_return(handoff, ...)` places a return frame next to
   the spec on the table, containing:
   - the deliverable, or a link to it;
   - what changed relative to the spec and why, only where it matters;
   - items that need the team, possibly none.

   If the return is empty, it counts as a silent success. The status changes
   and nobody is notified. Anything that should outlive the table is promoted
   into the corpus as its own page and linked back, for example a document
   or research findings. Code stays in GitHub, with a link. A prototype stays
   on the table as a frame.
6. **Close.** The team acts on the items in the return and closes the
   handoff. The closed table becomes the record of the question, the
   material, the mockups, the spec and the result. Nobody maintains a
   separate decision log.

New commands: `get_handoff` and `submit_return`, plus the commands the
table itself needs for cards and frames.

## Status

**2026-12-09: the tldraw drafting table is removed.** Boards (an HTML
board of notes, cards, stamps, sections and mocks) are the canvas. The
notes below on the tldraw table are kept for the record.

**Drafting table prototype (step 2): built and checked in a headless
browser, 2026-12-08.**

- A drafting table is a `page` with `notion.page/layout = table`. Sidebar,
  trash, favourites and breadcrumbs work unchanged. Each canvas shape or
  binding is a child entity holding its full tldraw record, its plain text
  (so workspace search finds notes) and, for reference cards, an entity
  reference to the corpus item. Commands: `create_page` with
  `layout: "table"`, `get_table`, `update_table`. `get_page` gives agents a
  summary of what is on a table.
- The canvas is tldraw 5.7.0, bundled by `npm install && npm run build` in
  `notion-dialog/table/` into `web/vendor/table/` (not committed). The
  assets are self-hosted, so it works offline. For the hosted team test,
  `npm run build:test` builds it with `NODE_ENV=development`, which tldraw
  documents as a development environment that needs no licence key; that
  this test counts as development is Jack's decision (2026-12-08).
- Reference cards show a live page, database, row or passage, and update
  when the source changes. They can be added with "Add from corpus" or by
  dragging a page from the sidebar. Changes from other tabs and from agents
  appear without a reload. Undo inside the canvas is tldraw's own, and it
  syncs.
- Licence: tldraw allows internal development and testing only. Production
  needs a licence key. tldraw shows a "Get a license for production" mark,
  and its licence says it may send usage data for licence checks.

- Canvas input: tldraw ignores wheel, pinch and shortcuts unless its
  editor is focused. The table now keeps it focused and moves keyboard
  focus into the canvas when nothing else has it. Checked in headless
  Chrome:
  - wheel pan and ctrl-wheel pinch (the events a Mac trackpad sends);
  - the tool keys, zoom keys, Cmd+A, Escape, arrow nudge, Enter to edit,
    Cmd+D, Backspace, undo and redo, all synced to the server and applied
    once;
  - typing in the title does not trigger tools, and Cmd+K still opens
    search;
  - dragging cards, notes and the hand tool.

  Reference cards had been blocking drags. Fixed.
- Version history: a table's versions are its canvas records, replayed from
  the branch's claim history. The history view shows each version on a
  read-only canvas with the camera held still and changed shapes outlined.
  Restore puts the records back as one step and the live canvas follows.
  Cmd+Z on the canvas does not undo a restore; restore the newer version
  instead.

Found while testing:

- Agents should not write raw tldraw records. A hand-written note without
  `textLastEditedBy` fails tldraw's validation, and the canvas skips such
  records and reports them. Agents now use `add_to_table` instead. They
  describe notes (`text`, `color`) and cards (`target`), and the server
  writes records the canvas accepts. Items can be placed at `x`/`y` or
  `near` a shape; otherwise they go in a row below the existing content.
  All the items from one call undo as a single step. `get_page` lists a
  table's shapes with positions and sizes, so an agent can see the layout.
  Checked over MCP against an open table: the items appear live and
  nothing is rejected. Mockups on the table, such as `dialog-canvas`
  frames, are not supported yet.
- Records are stored as the current tldraw version writes them. Upgrading
  tldraw would need its record migrations run on load.
- Pasted images are not saved yet (asset records are not synced).
- Every save (about every 300 ms while editing) is a version, so history
  gets long quickly. Grouping saves into sessions is a follow-up.
- A card in an old version shows its source page as it is now, not as it
  was then.
- Not checked yet: a real trackpad and Safari, copy and paste, Space-drag
  panning, dark mode, and two tabs editing the same shape at the same
  time.

## How we test it

Use the loop on our own work, starting with the next real question that
comes out of a meeting. Then run it on one question from Gavin's work and
one from Eileen's.

Signs that it works:
- people actually do the sense-making on the table, and only paste in
  material collected elsewhere;
- the agent's deliverable is acceptable without anyone re-explaining
  context in chat;
- returns are short, and the team acts on them;
- someone who was not there understands a closed table in about five
  minutes.

Signs that it fails:
- the thinking still happens in FigJam or chat;
- the spec has to be rewritten as a prompt before the agent can use it;
- returns are ignored, or include so much that they turn back into
  session logs.

## Experiments to run on the same setup

- **How much structure to prescribe.** Compare three versions of the ship
  step:
  - **free-form**: the spec region as the team left it;
  - **agent read-back**: before starting, the agent writes down what it
    understood was decided, what is still open, and what it will decide
    itself, and the team corrects it;
  - **structured**: decision records with fixed fields.

  Use the same tasks for all three and repeat each run, because results vary
  between runs. Judge the deliverables without knowing which version
  produced them. Also count wrong assumptions and how much effort the team
  spent on the spec. Adopt structure only if it clearly wins.
- **What the table leaves out.** Look at what agents read outside the
  table. If agents keep looking up the same kinds of material, the table
  should suggest that material before shipping.

## Later

- Presence: cursors, names, and a server that teammates can actually reach.
- Agents running centrally, with a real Ship button and no copy-paste.
- Syncing outside sources (transcripts first), then two-way sync. Build
  this only if the loop proves useful.
- A deliberately rough look for tables, against the polished look of the
  corpus.
- Privacy and full context (Eileen's suggested edge).

## Inputs we still need

- Gavin: the synthesis-board prototype, as a reference for the table.
- A short review of tools that combine documents and canvases: AFFiNE,
  Whimsical, Muse, Obsidian Canvas, tldraw.

## Open questions

- If the table changes while the agent is working, should the agent find
  out? Start with a "changed since ship" banner and let a person decide.
- At what point should returns stop going only to the table and start
  notifying people outside the tool?
