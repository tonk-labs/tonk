# Automerge text for notion-dialog blocks

**Status: Building.** Automerge changes, saved in isolation at their base, are the default; the web editor merges.

## The question

Can notion-dialog keep every writer's typing when two people (or a person
and an agent) edit the same paragraph at once, by holding each block's text
as an Automerge document, and what does that cost in space and time
against the whole-text store it has now?

## What happens now

A save sends the block's whole text and the server keeps the last one
(`notion.block/text`, `Pick::Last`). A tab that reloads keeps its unsent
text, so it never shows the other writer's characters and goes on
overwriting them. Measured on 2026-12-09 with one browser tab typing a-z at
the end of a paragraph while a simulated tab typed A-Z at its start: the
result was `YZ | abcdefghijklmnopqrstuvwxyz`, 24 of the other writer's 26
characters lost. Writers in different paragraphs lost nothing in three runs.

## Hypothesis

A save that names the version it was typed against (Automerge heads), and
is merged into the block's document at that version, keeps every
character either writer typed. The cost is dominated by what dialog already
pays per commit, so it stays a modest multiple of the current store:

- **Space:** dialog keeps every committed value in its archive, and the
  real workspace already holds 10.2 GB for 1.8 MB of text. Storing each
  Automerge change as one fact adds bytes proportional to the edit, not to
  the document; storing the whole saved document on every save adds bytes
  proportional to the document each time and should grow much faster.
- **Time:** an edit at the current heads applies directly; an edit at
  stale heads needs the document at that version, which costs in
  proportion to the history since. Tonk's notebook stack measured a
  busy-paragraph save p95 of 47 ms against 14 ms for plain dialog
  ([tonk#1390](https://github.com/tonk-labs/tonk/pull/1390),
  `bench/perf/notebook/README.md`).

## Measured against

`plain-matched`: the plain store (`main`'s whole-text, last-writer-wins
`notion.block/text`) replaying, save by save, the exact merged text a
merging variant produced, so it keeps the same text and merges nothing.
Changed from `plain` on 2026-12-09 by Jack, after the second sitting
showed dialog's commit grows with the stored text and `plain`, which loses
text, was the cheaper for it (journal, 2026-12-09). Every variant is a
setting of one build:

| variant | text is | a save with a stale base |
|---|---|---|
| `plain` | `notion.block/text`, last writer wins (main) | overwrites |
| `plain-matched` | `plain`, replaying a merging run's merged texts | (merges nothing) |
| `rebase` | `notion.block/text`; the save carries the text it started from | three-way merge of characters against the current text, no new storage |
| `am-changes` | an Automerge document per block; each change is one fact, the text a projection | merged at its heads |
| `am-doc` | an Automerge document per block, its whole saved bytes one fact, overwritten each save; the text a projection | merged at its heads |

`rebase` is here because it is the cheapest change that could answer the
question: if it keeps nearly every character at plain's cost, Automerge
must earn its cost on something else (history, agent edits, offline).

## Success

All of, on the matched workloads in `evaluation.md`, release build:

- **No lost characters:** every inserted marker present at the end of the
  `review` and `typing` workloads (100%).
- **Save p95 on the busiest paragraph at day ten** at most 3x `plain-matched`, and
  under 50 ms.
- **Store growth at day ten** at most 1.5x `plain-matched`.
- **Page open (`get_page`), warm and after reopening the store,** within
  1.25x `plain-matched`; **version history** within 1.5x.

## Failure

Any of:

- characters lost by an Automerge variant (a correctness bug, not a cost);
- save p95 on the busiest paragraph above 10x `plain-matched` or above 200 ms;
- store growth above 3x `plain-matched`;
- page open above 2x `plain-matched`.

## The middle

Between the two, Jack weighs the cost against the gain on the numbers.
`rebase` against the best Automerge variant is the comparison that decides
whether Automerge is worth its dependency here.
