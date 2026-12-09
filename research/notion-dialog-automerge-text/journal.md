# Journal

## Where things stand

**Exploring.** Four variants behind `NOTION_TEXT_STORE`, measured on three
workloads, three interleaved runs each ([results](results/2026-12-09.md)).
Every merging variant kept every marker; `plain` kept 27% to 70%. Against
the bars: `rebase` holds space (1.00x to 1.18x) and reads, and misses the
save bar narrowly where one paragraph is busy (3.1x to 3.4x, 14 ms p95).
Both Automerge variants miss the save bar (6x to 8.5x, under 50 ms) and the
space bar (am-doc 1.5x to 1.7x, am-changes 2.1x), and trip the page-open
failure bar after a reopen (2.1x, 2.3x; under 2 ms). Their save time rises
with every day of history. Next: profile an Automerge save to see whether
that growth is the historical fork, and decide with Jack between `rebase`
and a cached Automerge.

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

## How to reproduce

The scripts are outside the repository for now, in
`/tmp/claude-501/textbench` (`gen.py`, `run.sh`, `report.py`); they move to
`research/notion-dialog-automerge-text-artifacts` with the harness before
any pull request.

```sh
python3 gen.py <repo> traces                 # the three traces, seed 731
cargo test --release -p notion-dialog --no-run
cp target/release/deps/notion_dialog-<hash> bench-bin
./run.sh ./bench-bin .                       # 36 runs, about 12 minutes
python3 report.py runs report                # tables.md and the SVG charts
```

