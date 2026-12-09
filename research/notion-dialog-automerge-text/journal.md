# Journal

## Where things stand

**Building.** Cached Automerge chosen against `plain-matched`. Seven variants measured on three workloads, three
interleaved runs each ([first sitting](results/2026-12-09.md),
[second](results/2026-12-09-cache.md)). Every merging variant kept every
marker. Profiling showed the Automerge save growing on two costs: rebuilding
the document at the save's version (0.5 to 19 ms) and dialog's commit, which
grows with the stored text in every variant that keeps the text. A cache of
sixteen recent versions per block removes the rebuild (64 of 64 hits on the
busy paragraph) and halves the busy save p95 (concentrated 30 to 18 ms), at
up to twice the memory. Against `plain-matched` (plain keeping the same
merged text), cached am-changes costs 1.5x to 2.2x the save p95 and 1.9x to
2.3x the store; `rebase` 1.2x to 1.3x and 0.9x to 1.1x. Next: Jack decides
the baseline the bars use, and between `rebase` and cached Automerge.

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

Commits: `baf4061992`.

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

Commits: `e20f95f9c9`.

## 2026-12-09 — Decision: baseline and direction

**Question.** Which baseline the bars mean, and which variant to pursue.

**Decision.** Jack: the bars are judged against `plain-matched`, since
`plain`'s cheapness comes from losing text; continue with cached
Automerge, and look for ways to reduce its storage and memory. The topic
moves to **Building**. Against `plain-matched` the open misses are store
growth (am-changes+cache 1.85x to 2.29x against 1.5x), memory (2.0x to
3.0x, no bar) and, on the uniform workload, page open after reopening
(2.06x against the 2x failure bar, 1.66 ms).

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
python3 report.py runs report                # tables.md and the SVG charts
python3 report.py runs2 report2
TEXTBENCH_PROFILE=1 …                        # per-stage times on each save row
```

