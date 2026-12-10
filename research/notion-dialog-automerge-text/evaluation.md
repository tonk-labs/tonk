# Evaluation

Every axis runs all four variants (`plain`, `rebase`, `am-changes`,
`am-doc`) from one release build, chosen with `NOTION_TEXT_STORE`, in
process through notion-dialog's own command layer (`commands::run`), so a
save pays for everything a browser save pays for on the server: the plan,
the write gate, undo recording, the event and dialog's commit. Browser
rendering and the network are outside it.

## Workloads

Both are traces generated once from a seed by `gen.py` and replayed by every
variant; each writer keeps its own view of every block (the text it last
read and the version it was typed against) and edits that, as a tab does.

- **`review`**, matched to tonk#1390's notebook workload: ten writers,
  twelve blocks, twenty rounds a day of ten saves, ten workdays (2,000
  saves). At the start of a round every writer reads every block; their
  saves then land in random order against that snapshot. Edits insert a
  marked phrase, replace a word or delete a word. Two shapes:
  **concentrated** (40% of saves to the first block, the rest uniform) and
  **uniform**.
- **`typing`**, matched to how notion-dialog's editor saves: three writers
  type into one paragraph at once, each at its own place in it, each save
  one to four characters (the editor sends a block's text 350 ms after the
  last keystroke). After a save a writer sees the others' text with some
  probability, as a tab does when their events arrive. 2,100 saves.

The block texts are public prose from this repository, twelve paragraphs
sized to the real workspace's shape (below). The traces are not committed.

### The real workspace's shape

Measured on 2026-12-09 from the team workspace notion-dialog serves (counts
only): 391 pages, 15,656 text blocks holding 1.79 MB of text; a block is
63 bytes at the median, 305 at p90, 628 at p99, 1,840 at most; a page holds
11 blocks at the median and 75 at p90. Its dialog store is 10.2 GB.

## Axes

| axis | reports | status |
|---|---|---|
| **Kept characters** | of the markers writers finished typing or inserting, how many are in the final text | run 2026-12-09, [results](results/2026-12-09.md) |
| **Save latency** | per save: p50, p95, max; split by the busy block and the rest, and by stale or current base; per day | run 2026-12-09, [results](results/2026-12-09.md) |
| **Store growth** | bytes of files under the store above the empty store, per day; allocated bytes | run 2026-12-09, [results](results/2026-12-09.md) |
| **Page open** | `get_page` of the page holding the blocks, warm (median of 10) and after reopening the store (first read) | run 2026-12-09, [results](results/2026-12-09.md) |
| **Version history** | `page_history` of that page, warm | run 2026-12-09, [results](results/2026-12-09.md) |
| **Reopen** | `Store::open` plus the first read | run 2026-12-09, [results](results/2026-12-09.md) |
| **Memory** | the process's peak resident set at the end of a run | run 2026-12-09, [results](results/2026-12-09.md) |

Three runs of every variant on every workload, interleaved (A, B, C, D, A,
B, C, D, ...), nothing else running. A difference inside the spread between
runs is noise.

## Harness

`textbench` (an ignored test in the server crate) replays a trace against
one variant into a fresh store and writes one JSON line per save and per
day; `run.sh` interleaves the variants and runs; `report.py` makes the
tables and charts. All three live on `research/notion-dialog-automerge-text-artifacts`.
