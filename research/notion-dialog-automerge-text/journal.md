# Journal

## Where things stand

**Building.** `am-changes` with saves isolated at their base is
notion-dialog's default text store (decided on the [third
sitting](results/2026-12-09-reduce.md); the [first](results/2026-12-09.md)
and [second](results/2026-12-09-cache.md) are kept for the record). Every
merging variant kept every marker. Against `plain-matched`: store about 2x
(the bar was 1.5x), reads within 1.2x warm, memory 1.6x to 1.8x. Dialog's
commit rewrites index leaves of 40 to 62 KB for each distinct key a save
touches, which is where the extra store comes from; reductions load
alongside what is stored, so they can land later.

The web editor names the version each save was typed against, for
paragraphs, paragraphs it has just created (typed, pasted, duplicated, or
moved into a new page) and page titles, and shows merged text with the caret
kept in place. Checked in a browser with two tabs; there are no automated
web tests.

Undo and redo reverse only the member's own edits, and joining a
paragraph keeps typing the joining tab had not seen. Open: a split leaves
another writer's typing in the moved half at the end of the first half
(kept, misplaced); the database header title, typed live, still keeps the
last save; Markdown markup two writers change at once can merge into
markup neither wrote; never run on the real workspace. The harness
(`server/src/textbench.rs`) is still in the pull request, and the scripts
are outside the repository.

## Datasets

Traces from `gen.py`, seed 731, outside the repository
(`/tmp/claude-501/textbench/traces`), over twelve public paragraphs from
`docs/` sized like the real workspace's blocks (40 to 1,064 bytes, 3,080
in all):

| trace | saves | sha256 (first 12) |
|---|---:|---|
| `review-concentrated` | 2,000 | `d9b8dd8fc45d` |
| `review-uniform` | 2,000 | `75c8bf02cb45` |
| `typing` | 2,100 | `a7c6fe0ed388` |

## 2026-12-09 — Do two writers in one paragraph lose each other's typing?

**Question.** Whether notion-dialog as it is keeps both writers' edits to
one paragraph, and to two paragraphs of one page.

**Method.** One headless browser tab typed into a page through the editor
(`insertText`, one character every 90 to 110 ms) while a second writer
saved through the API, as a tab does: read the paragraph, change it, send
its whole text. Release build, team workspace.

**Results.**

| case | runs | kept |
|---|---:|---|
| different paragraphs, 35 saves by the other writer | 3 | all; no caret jumps |
| same paragraph, a-z at the end against A-Z at the start | 1 | 2 of the other writer's 26 characters: `YZ \| abcdefghijklmnopqrstuvwxyz` |

**Decision.** Same-paragraph editing loses work silently and is the
problem to solve; different paragraphs do not need to change.

## 2026-12-09 — Does merging at a stale version keep both writers?

**Question.** Whether a save that names the version it was typed against,
merged there, keeps both writers, in each variant, through reopening the
store.

**Method.** `it_keeps_both_writers_typing_in_one_paragraph`: from one
version A prepends a word and B appends one; B then types on from its own
answer; the store reopens; a third save from the first version follows.

**Results.** `rebase`, `am-changes` and `am-doc` end with every writer's
words; `plain` keeps the last save. The first version answered the merged
document's heads; a writer typing on from them sends text without the
other writer's word, and the diff from them deletes it. Reverting the
answer to the merged heads fails the test (`Then` deleted); answering the
writer's own line (the fork's heads, as tonk's `Written` does) passes.

**Decision.** A save answers the heads of the writer's own line.

Commits: `8a66ece960`.

## 2026-12-09 — Smoke: day one of each workload, debug build

**Question.** Whether the harness measures what it claims before timed
runs.

**Method.** The first day of `review-concentrated` (200 saves) and
`typing` (210) in every variant.

**Results.**

| variant | review kept | typing kept |
|---|---:|---:|
| `plain` | 66 / 116 | 16 / 48 |
| `rebase` | 116 / 116 | 48 / 48 |
| `am-changes` | 116 / 116 | 48 / 48 |
| `am-doc` | 116 / 116 | 48 / 48 |

The first pass had each merging variant at 115 / 116. The lost marker had
been inserted before the first word of a five-word block in the round
another writer replaced that word. Merged character by character, a letter
of the replacement landed against the marker (`r<m0035>`), and the harness,
which protects only words that start with a marker, let a later edit
delete that word. Nothing was lost by the merge; the harness now protects
any word containing a marker.

That is still a finding about character merges: concurrent edits at one
position can interleave into one word. Every character survives, but the
text can read wrongly until someone fixes it.

**Decision.** Run the full interleaved set.

## 2026-12-09 — What does each variant cost, and does it keep everything?

**Question.** Each variant's kept characters, save time, store growth and
read times against `plain`, on the three workloads.

**Method.** Release build, three runs of each of four variants on each of
three traces (36 runs), interleaved; `textbench` through `commands::run`;
the store reopened at every day's checkpoint. [Results](results/2026-12-09.md).

**Results.** Medians of three runs, as ratios to `plain` (absolute values
in the results):

| measure | rebase | am-changes | am-doc |
|---|---:|---:|---:|
| kept markers, all runs | 100% | 100% | 100% |
| busy-paragraph save p95, day 10, concentrated | 3.08x (13.7 ms) | 6.44x (28.6 ms) | 6.75x (30.0 ms) |
| same, uniform | 1.15x | 2.55x | 3.66x |
| same, typing | 3.37x (13.9 ms) | 8.51x (35.0 ms) | 8.57x (35.2 ms) |
| store growth, day 10 | 1.00x to 1.18x | 2.05x to 2.13x | 1.52x to 1.70x |
| page open warm | 0.97x to 1.07x | 1.12x to 1.46x | 1.12x to 1.28x |
| page open after reopen | 0.88x to 1.31x | 1.71x to 2.10x | 1.32x to 2.31x |
| version history | 1.01x to 1.21x | 1.19x to 1.51x | 1.47x to 2.54x |
| peak memory | 1.1x to 1.2x | 1.7x to 2.3x | 1.5x to 2.3x |

`plain` kept 660 of 1,200 markers (concentrated), 800 of 1,140 (uniform)
and 159 of 476 (typing), identically in each run.

Against the bars set before the runs: no variant lost a character. `rebase`
meets every success bar except the busy-paragraph save on two workloads
(3.08x, 3.37x against 3x). Both Automerge variants miss the save and space
success bars, and each trips one failure bar, page open after reopening the
store above 2x (am-changes 2.10x concentrated, am-doc 2.31x uniform), at
under 2 ms absolute. That bar may have been the wrong measure, a ratio of
two times under 2 ms; it stays as written unless Jack moves it.

Two shapes in the per-day charts matter more than day ten. The Automerge
variants' save p95 rises steadily with history (concentrated: 5 ms on day 1,
29 ms on day 10) while `plain` stays near 4 ms, so a paragraph edited for
months would keep slowing; that the cost is the historical fork a stale
save needs is a hypothesis, not measured. And dialog dominates space in
every variant: `plain` grows 342 MB for 2,000 saves of a 3 KB page, about
170 KB a save, against which the Automerge facts double it rather than add
their own few hundred bytes. am-changes, which writes the smallest values,
grows most: two facts per change on a new entity cost dialog more than one
larger value on an existing one.

**Decision.** Not decided. `rebase` is the cheapest answer that kept
everything here. What would decide between it and Automerge: a profile of
the Automerge save (is the growth the fork, and does a base cache like
tonk's flatten it), and whether exact history of concurrent edits (offline
work, agents saving without a base) is worth roughly twice the store.

## 2026-12-09 — Where does an Automerge save's time go, and does a base cache help?

**Question.** Which stage of an Automerge save grows with history, and
whether keeping recent versions in memory, as tonk#1390 does, removes it.

**Method.** Elapsed-time probes around each stage of a save, switched on by
the harness; one profiled run of each merging variant on
`review-concentrated` and `typing`. Then `NOTION_TEXT_CACHE=1`: each block
keeps up to sixteen recent versions in memory (the document after each
save, and each writer's own line after a merged save) and a save typed
against one clones it instead of calling `fork_at`. Then a second sitting of
63 uninstrumented runs, seven variants interleaved, adding `plain-matched`:
the plain store replaying the exact merged texts `am-changes+cache`
produced in the same round.

**Results.** [Second sitting](results/2026-12-09-cache.md). Busy-paragraph
day-ten means, profiled:

| stage, ms | am-changes | +cache | rebase |
|---|---:|---:|---:|
| rebuild (`fork_at`), concentrated / typing | 10.6 / 18.7 | 0.0 / 0.8 | - |
| dialog commit, concentrated | 11.6 | 10.0 | 9.4 |
| total, concentrated / typing | 24.8 / 34.9 | 12.8 / 13.1 | 12.3 / 11.5 |

Uninstrumented medians of three, as ratios to `plain-matched`:

| measure | rebase | am-changes | am-changes+cache | am-doc | am-doc+cache |
|---|---:|---:|---:|---:|---:|
| busy save p95, concentrated | 1.28x | 2.62x | 1.53x (17.7 ms) | 2.95x | 1.71x (19.8 ms) |
| busy save p95, uniform | 1.25x | 2.17x | 2.21x (8.1 ms) | 4.09x | 3.26x (12.0 ms) |
| busy save p95, typing | 1.18x | 2.93x | 2.15x (25.8 ms) | 3.16x | 1.99x (23.9 ms) |
| store growth | 0.85x to 1.13x | 1.70x to 2.16x | 1.85x to 2.29x | 1.26x to 1.63x | 1.19x to 1.64x |
| page open after reopen | 0.87x to 1.19x | 1.18x to 1.79x | 1.23x to 2.06x | 1.13x to 2.66x | 0.99x to 2.68x |
| peak memory | 0.83x to 1.08x | 1.51x to 1.66x | 1.98x to 2.97x | 1.43x to 1.62x | 1.56x to 3.34x |

`plain` itself, against `plain-matched`: 0.36x to 1.02x the save p95 and
0.76x to 1.04x the store.

Three things changed what the first sitting said:

- **The plain baseline was flattering.** Dialog's commit grows with the
  text it stores (1.9 to 3.7 ms on day one, 9 to 13 ms on day ten in every
  variant that keeps the text). `plain` loses text, so its paragraphs stay
  short and its save time flat; keeping the same text in the plain store
  costs 2.6x to 2.8x `plain`'s save p95 on the busy workloads. The success
  and failure bars were written against `plain`; against `plain-matched`,
  the cost of merging is what is left. The bars stay as written until Jack
  says which baseline they mean.
- **The cache removes the history-bound cost.** Rebuilds fell from 10.6 to
  18.7 ms to under 1 ms; the cached curves now climb with `plain-matched`,
  a few milliseconds above it, instead of faster. It does nothing on the
  uniform workload, where few saves share a stale version.
- **The cache costs memory.** Peak memory rose from 384 to 705 MB
  (am-changes) and to 793 MB (am-doc) on typing, where one paragraph has
  2,100 changes and sixteen clones of it are kept. A server with many busy
  paragraphs would need a bound across blocks, not only per block.

Store growth did not change with the cache (the ranges overlap).

**Decision.** Not decided. With the cache, am-changes is within the 3x save
bar against either baseline's busy workloads and under 50 ms, but misses
the space bar (1.85x to 2.29x against `plain-matched`) and, on uniform, the
page-open-after-reopen failure bar (2.06x, 1.66 ms). `rebase` meets every
bar against `plain-matched`. The choice is whether the exact history of
concurrent edits is worth about twice the store and the cache's memory.

Commits: `b64f005087`.

## 2026-12-09 — Decision: baseline and direction

**Question.** Which baseline the bars mean, and which variant to pursue.

**Decision.** Jack: the bars are judged against `plain-matched`, since
`plain`'s cheapness comes from losing text; continue with cached
Automerge, and look for ways to reduce its storage and memory. The topic
moves to **Building**. Against `plain-matched` the open misses are store
growth (am-changes+cache 1.85x to 2.29x against 1.5x), memory (2.0x to
3.0x, no bar) and, on the uniform workload, page open after reopening
(2.06x against the 2x failure bar, 1.66 ms).

## 2026-12-09 — Where does the Automerge store's extra space come from?

**Question.** Which part of a cached Automerge save makes the store about
twice `plain-matched`: the Automerge bytes, or something dialog does with
them.

**Method.** Day one of `typing` (210 saves, a one-day cut of the trace,
sha256 `04c1ccc2c4f0`) under `plain-matched`, `am-changes+cache` and
`am-doc+cache`, one run each; the store's files sized by directory.

**Results.** Almost the whole store is dialog's index nodes
(`workspace/archive/index`), each 40 to 62 KB: plain-matched writes about
three a save. At day one plain-matched held 12.9 MB, `am-changes+cache`
27.5 MB and `am-doc+cache` 26.9 MB; the Automerge change bytes of a typing
save are a few hundred bytes. A save costs roughly the index leaves it
touches times their size, so what matters is how many distinct keys a save
writes, not how many bytes: `am-changes` writes the text, the heads, and
two facts on a new entity whose id is random, so a different leaf.

**Decision.** Try layouts that write fewer distinct keys (next entry).
Dialog's leaf size (fanout 256 by default) sets the price of every key,
plain's included; it is dialog's, not this topic's, to move.

## 2026-12-09 — Fewer keys a save, and the cost of the version cache

**Question.** How much each layout change saves, and what the version cache
costs in memory and for what.

**Method.** Settings of one build (commit `01ddb9ab1d`):
`NOTION_TEXT_HEADS=0` (no heads fact; a read opens the document for them),
`NOTION_TEXT_CHANGES=prefixed` (change entities named after their block,
so they sort beside it) or `=block` (changes as a many-valued attribute of
the block, no entity), `NOTION_TEXT_BASES` (versions cached per block),
`NOTION_TEXT_CACHE_TOTAL` (across blocks). Profiling recorded how far back
each cache hit was. One run each, to choose what the sitting measures; the
same-paragraph test passes under every layout and fails if a read after
reopening gets no heads.

**Results.** Day one of `typing`, store:

| layout (all `am-changes+cache`) | MB | page open after reopen, ms |
|---|---:|---:|
| as before | 23.4 | 1.14 |
| no heads | 20.6 | 5.41 |
| prefixed change entities | 24.7 | 1.01 |
| changes on the block | 21.3 | 1.07 |
| changes on the block, no heads | 18.3 | 4.73 |
| (`plain-matched`) | 12.9 | |

Whole `typing` trace, cache settings: a cap of 8 versions per block cut
peak memory from 858 to 582 MB but raised misses from 77 to 327 saves; a
cap of 16 or 64 across blocks changed nothing, since the trace's saves
fall on one hot paragraph. A cached version of that paragraph is about
30 MB: each is a whole document with its history. Hits were spread back
to the fifteenth version (8 versions caught 85% of them). The same store
measured 686 to 937 MB across these four runs: change hashes are random,
so dialog's node boundaries move; storage needs the full three runs.

**Decision.** Prefixed entities are dropped. Dropping heads trades store
for page open, against the bar page open is closest to; it is kept as a
variant to measure. The cache's memory cannot be capped away without
giving back the time it bought; the next entry replaces it.

## 2026-12-09 — Saving against an old version without a fork

**Question.** Whether a save typed against an older version can be made
without the fork the cache exists to keep cheap.

**Method.** Automerge 0.12's `AutoCommit::isolate(heads)` makes the next
changes depend on `heads` alone and reads at that version; `integrate()`
returns to the merged document. `NOTION_TEXT_ISOLATE=1` makes a save
against an older version: isolate at its base, set a fresh actor,
`update_text`, commit (its hash is the writer's own line), integrate. No
version is kept. The same-paragraph test covers it and fails if the save
is not isolated. Whole `typing` trace, profiled, one run each.

**Results.**

| | peak RSS, MB | busy save p95, ms | a save against an old version |
|---|---:|---:|---|
| `am-changes` (fork) | 316 | 29.5 | `fork_at` 8.5 ms mean |
| `am-changes+cache` | 858 | 17.4 | cached fork 0.16 ms, 77 misses at `fork_at` |
| `am-changes`, isolated | 356 | 14.4 | `isolate` + `integrate` 0.6 ms mean, no misses |

**Decision.** Isolation replaces the cache: the uncached memory with a
better p95 than the cache. The third sitting measures it with the layouts
against `plain-matched`.

## 2026-12-09 — Third sitting: isolation and fewer keys against plain-matched

**Question.** Which of isolation, changes on the block, no heads fact and
the whole-document layout bring cached Automerge's store and memory
toward `plain-matched`, and at what cost elsewhere.

**Method.** Fifty-four runs, six variants by three workloads by three
interleaved rounds, commit `01ddb9ab1d`, `run3.sh`
([report](results/2026-12-09-reduce.md)).

**Results.** Every Automerge run kept every marker. Against
`plain-matched`, day ten:

| | store | peak RSS | busy save p95 | page open after reopen | history |
|---|---|---|---|---|---|
| `am-changes+cache` | 1.93-2.22x | 1.72-4.30x | 1.53-2.02x | 1.53-1.81x | 1.13-1.17x |
| `am-changes,isolate` | 1.86-2.23x | 1.64-1.80x | 1.42-2.05x | 1.44-1.64x | 1.10-1.19x |
| `…,isolate,block` | 1.73-2.04x | 1.54-1.95x | 1.76-2.14x | 4.13-4.17x | 1.06-1.10x |
| `…,isolate,block,heads0` | 1.38-1.61x | 1.34-1.52x | 1.62-2.00x | 29.6-37.7x | 1.03-1.06x |
| `am-doc,isolate` | 1.34-1.55x | 1.38-1.74x | 1.71-3.09x | 1.20-2.02x | 1.41-2.09x |

Isolation took the cache's memory away (typing 855 to 359 MB) at no store
cost; its save p95 is better than the cache's on typing, worse on
concentrated (22.5 against 18.2 ms), even on uniform. Changes on the
block make every read of the block read its changes: warm page open 6x,
which fails the 1.25x bar outright. No heads makes a cold page open
rebuild every edited document: 23 to 33 ms, against the 2x failure bar.
`am-doc,isolate` has the smallest store, 1.34x to 1.55x, close to the 1.5x
bar but inside the spread between runs, and pays on version history (1.4x
to 2.1x against 1.5x) and on uniform's save p95 (3.09x, past 3x) and page
open (2.02x).

**Decision.** Isolation replaces the version cache: same layouts, under
half the memory, no misses. Changes on the block and no heads are ruled
out by page open, so the store's remaining lever is how much each save
writes, not where. No variant meets every bar; the two candidates are
`am-changes,isolate` (reads near plain, store about 2x) and
`am-doc,isolate` (store about 1.45x, history and uniform saves over).
Jack weighs which; not decided. A next step would be `am-doc` with its
history read from the text facts rather than the document, which is what
makes its history slower.

## 2026-12-09 — Decision: am-changes with isolated saves, the default

**Decision.** Jack: `am-changes` with saves isolated at their base becomes
notion-dialog's default text store; the version cache, the fork path and
the ruled-out layouts are removed. Chosen over `am-doc,isolate` because its
reads stay near `plain-matched`, a save writes only its own change (am-doc
rewrites the whole document, so its cost grows with the paragraph's
history), and change facts named by their hash combine across replicas
where am-doc's single fact per block would conflict (reasoning, not
measured). It misses the store bar (about 2x against 1.5x); later
reductions (snapshots, batching change facts, dialog's node size) load
alongside what is stored, since a change applied twice is a no-op.

A block's first change is now made under an actor named for the block at
time zero, so two replicas starting the same block share it; with a
random one, a test showed one replica's later edit lost on merging.

Commits: `0c67b284e4`, `5eac154438`, `ff097c69b1`, `2651998663`. The
final build kept every marker on `review-concentrated` and `typing`, one
run each (busy save p95 16.9 and 15.5 ms, peak RSS 277 and 327 MB).

The web editor does not yet send `base`, so its saves still replace the
paragraph; only clients that send it (the API, agents) merge.

## 2026-12-09 — Does every edit in the editor keep the other writer's typing?

**Question.** With the web editor naming each save's version, which edits
still lose or misplace what another writer typed in the same paragraph?

**Method.** One headless tab typing while a second writer (the API, then a
second member's session) edited the same paragraph or title; server tests
for each race, each confirmed to fail before its fix.

**Results.**

| edit | before | now |
|---|---|---|
| typing, both writers | kept, caret kept | kept, caret kept |
| page title, both writers | kept, caret kept | kept, caret kept |
| new paragraph (typed, pasted, duplicated, turned into a page) | first save replaced | kept |
| undo or redo | others' typing since removed | only the member's own edits reversed |
| join (Backspace at a paragraph's start) | typing the tab had not seen deleted | kept, in place |
| split (Enter) | typing in the moved half stays in the first half | unchanged |
| sidebar rename, database row title | whole value replaced | unchanged: last save wins, by design |

Undo keeps, for each text edit of a step, the version it was typed on and
the version it made on its writer's own line; undoing makes the reverse
edit on that line and merges it, and the reverse is what redo reverses.

**Decision.** Split stays as it is: nothing is lost, and moving others'
typing with the half needs the split made on the server, following the
split point through the merge. Renames that replace a whole value keep
the last save; merging two whole rewrites character by character would
give neither.

Commits: `a2e26b307c`, `de90ee6f10`, `4284304b6b`.

## How to reproduce

The scripts are outside the repository for now, in
`/tmp/claude-501/textbench` (`gen.py`, `run.sh`, `report.py`); they move to
`research/notion-dialog-automerge-text-artifacts` with the harness before
any pull request.

```sh
python3 gen.py <repo> traces                 # the three traces, seed 731
cargo test --release -p notion-dialog --no-run
cp target/release/deps/notion_dialog-<hash> bench-bin
./run.sh ./bench-bin .                       # first sitting: 36 runs, ~12 minutes
./run2.sh ./bench-bin .                      # second sitting: 63 runs, ~17 minutes
./run3.sh ./bench-bin .                      # third sitting: 54 runs, ~20 minutes (variant.sh sets each variant's settings)
python3 report.py runs report                # tables.md and the SVG charts
python3 report.py runs2 report2
python3 report3.py runs3 report3
TEXTBENCH_PROFILE=1 …                        # per-stage times on each save row
```

