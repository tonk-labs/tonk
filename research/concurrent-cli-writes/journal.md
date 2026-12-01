# Journal: concurrent CLI writes on one replica

## Where things stand

Building (2026-11-25): decided on a queue per branch, then a daemon; the
report is in the topic's file.

Exploring. No upstream: H1 and H2 hold from N = 2; at N = 16, 81% of
evals fail; no write that reported success was lost. An unexplained head
publish before the eval's own commit appears only under contention (H5).
Next: the same with a local upstream (H3), and a cold eval on a space of
realistic size.

Update 2026-11-25: of five policies, queue and hybrid reach zero failures
in every run; queue was as fast or faster. See results/2026-11-25.

## Datasets

None: each run builds a fresh replica with one concept and asserts one
note per writer. Space size is the smallest possible, which flatters the
cold-start time.

## 2026-11-24 — which concurrent evals fail, and how

**Question.** With N evals at once on one replica and no upstream, which
fail, with which error, and is any write lost?

**Method.** `harness/run.sh`, N = 2, 4, 8, 16, interleaved, three rounds;
tonk `c0ec36e`, dev profile, 4 cores.

**Results.** [results/2026-11-24](results/2026-11-24.md). Failed, % of N:
50, 67, 58, 81. 47 version mismatches, 17 head-lock refusals, 0 other, 0
lost. 22 "could not retain revision for checkout" warnings, 6 of them on
evals that succeeded. Sequential cold eval: median 31 ms.

**Decision.** H1 and H2 confirmed; H4 not seen (no failure outside the
commit); a write that reports success lands. New, H5: under contention
some processes publish a branch head before their own commit, and a
successful commit can miss the checkout index.

Commits: harness at `c0ec36e`-based branch.

## How to reproduce

Harness scripts, experiment patches and per-run rows are not kept in the
repository; they are at [`9e36f0e`](https://github.com/tonk-labs/tonk/tree/9e36f0e/research/concurrent-cli-writes) (`harness/`, `results/`), on the
`research/concurrent-cli-writes-artifacts` branch.


```bash
cargo build -p tonk-cli --bin tonk
```

```bash
for r in 1 2 3; do for n in 2 4 8 16; do TONK=$PWD/target/debug/tonk research/concurrent-cli-writes/harness/run.sh $n r$r /tmp/runs; done; done
```

## 2026-11-25 — policies for a lost race

**Question.** Which of once, retry, backoff, queue, hybrid reach zero
failures, small writes and a long one?

**Method.** `harness/eval-policies.patch`; `run.sh` at N = 2-16 and
`starve.sh native 500 8`, three rounds, interleaved; `TONK_EVAL_WARM`
for a commit in a process that stays open. An earlier start was stopped
and discarded: a build ran during it.

**Results.** [results/2026-11-25](results/2026-11-25.md).

**Decision.** Queue and hybrid pass the bars; retry and backoff fail on
the long eval; once fails everywhere.

## 2026-11-30 — does the checkout index lose entries

**Question.** Under concurrent evals, is any committed revision missing
from the checkout index (`tonk/revisions`), or does the "could not retain
revision for checkout" warning only mean another process was writing the
same entry at that moment?

**Method.** `run.sh` from the artifacts branch (`9e36f0e`), changed only to
keep its work directory; tonk `origin/main` at `d84507d`, dev profile, 4
cores; N = 2, 4, 8, 16, three rounds. After each run, the index's
`version/` entries are listed *before* anything else reads the head, then
compared with every revision `tonk log` lists. The final head is always
indexed by the harness's own closing query (a read remembers the head it
resolves), so only intermediate revisions can show as missing.

**Results.**

| N | runs | revisions on the branch | missing from the index | retain warnings | on an eval that succeeded |
|---|---|---|---|---|---|
| 2 | 3 | 12 | 0 | 0 | 0 |
| 4 | 3 | 12 | 0 | 0 | 0 |
| 8 | 3 | 18 | 0 | 2 | 0 |
| 16 | 3 | 17 | 0 | 13 | 1 |

All 15 warnings were the same refusal: `Lock error: Concurrent write in
progress (lock …/tonk/revisions/{version,tree}/<key>.lock held)`. The
entries are content-addressed, so the other process was writing the same
bytes under the same key, and every such entry was present afterwards.

**Decision.** Nothing was lost in these runs: the warning is the file
store refusing a second writer of an identical entry, not a missing
entry. The earlier "6 successful commits not retained" (2026-11-24) was
counted from warnings, not from the index, so it overstated a loss that
did not happen. The index needs no lock of its own; a writer that finds
an entry's lock held can wait briefly and try again, since what it would
write is already being written. Reads can keep writing it unqueued.

## 2026-11-30 — the queue, built

**Question.** Does the per-branch queue as built (not the prototype) meet
the bars set on 2026-11-25: zero failed evals at 2-16 writers in three
rounds, the 500-note eval landing against 8 back-to-back writers, zero
lost writes?

**Method.** Branch `fix/concurrent-cli-writers` from `origin/main`
(`d84507d`): `tonk eval` with a claim waits for the active branch's
`flock` (`<replica>/queue/<branch>.lock`) before reading the head,
refreshes the head, and holds the lock until it has published; queries
and dry runs take none. Sync's pull, and the CLI's `Branch::transact`
writers on the site's branches, take the same lock. `run.sh` (kept work
directory, then the index check above) at N = 2, 4, 8, 16, three rounds;
`starve.sh native 500 8`, three rounds; dev profile, 4 cores. Same
machine and sitting as the `main` runs above.

**Results.**

| N | evals | failed | lost | retain warnings | revisions missing from the index | ms per eval, p50 / p95 (main) |
|---|---|---|---|---|---|---|
| 2 | 6 | 0 | 0 | 0 | 0 | 35 / 45 (30 / 32) |
| 4 | 12 | 0 | 0 | 0 | 0 | 38 / 62 (36 / 41) |
| 8 | 24 | 0 | 0 | 0 | 0 | 71 / 146 (54 / 64) |
| 16 | 48 | 0 | 0 | 0 | 0 | 148 / 227 (107 / 118) |

`main` in the same sitting failed 67 of 90 (its times are lower because a
failing eval stops at its first lost race). The 500-note eval landed on
its first try in 3 of 3 runs, in 251, 287 and 292 ms, while 169 short
writes landed around it and none failed.

**Decision.** The built queue meets the bars: zero failures, zero lost
writes, and the long eval lands first time, as the prototype did
(queue 151-194 / 233-293 ms at 16 on 2026-11-25). The retain retry
removed the warnings. Left for the daemon: warm caches (each eval still
pays a cold start, which is most of the time above) and fetching outside
the lock.
