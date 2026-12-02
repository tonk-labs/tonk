# Notebook collaboration workload

This native benchmark drives Tonk's production document session against a real on-disk Dialog site. It simulates ten writers sharing twelve Markdown blocks drawn from the project's design guide. Each weekday has twenty rounds of ten saved gestures. A round begins with every writer observing the same snapshot, then their writes land in random order. Each save uses its original heads and a stable gesture identity. Weekend days advance the simulated clock. The benchmark runs without wall-clock delays.

The edit generator inserts short review phrases, replaces words and deletes words at UTF-16 boundaries. The default workload explicitly directs 40% of saves to the first block, with the remainder uniformly distributed. The uniform comparison selects from all twelve blocks on every save. The test reopens the site and verifies every block's heads and text at every checkpoint.

## Observed results

Measured on arm64 macOS 27.0.1 using Rust 1.99.1, the repository Cargo test profile and production code at `09008f2689`. Both scenarios use seed 731. Each starts in its own empty site, with twelve blocks containing 4,615 UTF-8 bytes in total. MB and kB below are decimal. Each scenario contributes one measured run to the table. An earlier repeat of the concentrated scenario, before adding the separate archive counter, ended at 575.6 MB and a day-ten p95 of 712 ms. Storage reproduced closely. Tail latency varied substantially on this host.

| Workday | Total edits | Site MB, concentrated | Site MB, uniform | Save p95 ms, concentrated | Save p95 ms, uniform |
| ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | 200 | 23.0 | 22.0 | 30.6 | 14.6 |
| 3 | 600 | 103.2 | 96.7 | 91.0 | 26.2 |
| 5 | 1,000 | 214.8 | 207.5 | 161.9 | 34.2 |
| 8 | 1,600 | 418.0 | 410.6 | 284.6 | 52.4 |
| 10 | 2,000 | 575.0 | 563.0 | 366.9 | 61.9 |

![Daily native storage growth and save latency for both workloads](growth.png)

In the concentrated run, growth above the seeded site was 360.2 MB during week two and 213.4 MB during week one. Each week recorded exactly 1,000 edits. At day ten, 99.76% of the measured site growth above empty came from files under Dialog’s `main/archive`. The site added 11,273 regular files and used 605.3 MB of additional filesystem blocks.

The concentrated run ended with 18,232 visible UTF-8 bytes, 128,907 serialized cell bytes and 785,050 bytes of Base64 change payload in 2,024 branch records. Cumulative serialized cell writes were 29.3 MB. The difference between those figures and the site footprint makes archive object retention and per-commit index writes worth profiling. Directory totals alone cannot identify which internal objects account for the bytes or how much compaction could reclaim.

On day ten the median save on the busy block took 349.4 ms, and the median across saves on other blocks took 30.5 ms. Across the full concentrated run, 939 of 2,000 saves used stale heads for their target block. Opening a fresh site handle and reading all twelve blocks on day ten took 263.3 ms in the concentrated run and 163.6 ms in the uniform run.

[All daily measurements, including allocated bytes, cell writes and read times](results.csv)

## Reproduce

Run from the repository root. Keep competing workloads idle for latency comparisons.

```sh
export RUST_MIN_STACK=33554432
cargo test --locked -p tonk-cli --test cli two_week_notebook -- --ignored --nocapture
TONK_BENCH_FOCUS_PERCENT=0 cargo test --locked -p tonk-cli --test cli two_week_notebook -- --ignored --nocapture
TONK_FUZZ_CASES=128 TONK_FUZZ_STEPS=100 cargo test --locked -p tonk-cli --test cli fuzz_ten_writer_delivery
TONK_FUZZ_SEED=731 TONK_FUZZ_CASES=1 TONK_FUZZ_STEPS=2000 cargo test --locked -p tonk-cli --test cli fuzz_ten_writer_delivery
```

The benchmark emits one JSON object prefixed with `WORKLOAD` per simulated day, including the initial state. Change `TONK_BENCH_DAYS`, `TONK_BENCH_ROUNDS` or `TONK_BENCH_SEED` to vary the workload. The seed controls the pseudo-random choices. Site identities, hashes and ordering of concurrent text can differ between runs.

## Measurements

- **Site bytes** sum the lengths of every regular file under the native site after subtracting the empty site's size. This includes retained Dialog archive objects, memory and other site data. **Archive bytes** measure the contribution from files under `main/archive`, also relative to the empty site. No explicit garbage collection or pruning runs during the benchmark. **Allocated bytes** sum the filesystem block allocation reported for those files on Unix. Both exclude profile data and filesystem directory metadata.
- **Encoded change bytes** sum the actual Base64 change payloads in the current branch. **Cell bytes** sum the latest serialized Automerge cells for the twelve blocks. Both are components or representations of data already reflected in the site measurement.
- **Cumulative cell writes** sum the serialized cell size reported by each successful gesture, excluding seeding. This measures logical cell payload written by a single replica. Filesystem metadata, archive traffic and disk-controller writes are outside this counter.
- **Save latency** times each successful `session::write_request`, including the cell write and branch publication. Each daily percentile covers 200 saves. **Warm read** reads all blocks through the existing handle. **Reopen** opens a new site and reads all blocks with the operating system's file cache still available.
- The ten writers are logical authors with independent observed bases sharing one native persistence path. Saves land serially. These timings exclude browser rendering, notebook query overlays, network transport, authenticated sessions, server storage billing and simultaneous OS-level write contention.

## Randomized correctness test

Ten separate in-memory replicas begin from identical multilingual text. Writers cycle through all ten, editing offline, selectively merging, retrying identified requests and reloading serialized states. Each replica receives all final packets in its own shuffled order. The test checks identical heads and text, the exact set of generated change hashes, replay idempotence and each individual historical text against a plain-string splice oracle. The default test runs four short seeds. The extended command runs 128 seeds. Reproduce a failing case using the seed and step count in the error. The generator exercises valid editing and delivery operations.

The recorded extended run passed all 128 seeds at 100 edits each. A second run using seed 731 passed with 2,000 edits in one history. Across both runs, all ten peers converged in each case and every generated historical text matched its expected value. The CLI document regression group also passed with 35 tests and two ignored by default. The on-disk benchmark was exercised separately.

## Matched plain Dialog baseline

The same benchmark now also emits `PLAIN` rows. After timing each Automerge save, the harness records the edited block and its exact resulting Markdown. Once the Automerge run finishes, the harness creates a fresh native Dialog site, seeds the same twelve entities in the same order, and replays that trace. Each seed or edit publishes one transaction assigning the full Markdown string to `xyz.tonk.notebook.block/source` with the single-valued `Pick::Last` policy. Every daily checkpoint reopens the site and verifies that each entity has exactly one source value matching its expected text.

The control measures the cost of persisting already-merged text. It receives concurrent edits in their resolved order and receives the merged string for free. The Automerge timing includes applying stale-base splices, preserving change identities and publishing reachable history. Both arms use the same native filesystem and count growth relative to their own empty site. Reopen timings read all twelve blocks using a fresh handle with the OS cache still available. Each arm has one run per editing pattern, with the Automerge arm first.

| Editing pattern | Workday | Plain site MB | Automerge site MB | Plain save p95 ms | Automerge save p95 ms |
| --- | ---: | ---: | ---: | ---: | ---: |
| Concentrated | 1 | 16.5 | 22.8 | 4.9 | 33.0 |
| Concentrated | 5 | 147.7 | 207.7 | 6.0 | 177.4 |
| Concentrated | 10 | 358.6 | 563.3 | 13.1 | 380.5 |
| Uniform | 1 | 15.8 | 19.4 | 4.6 | 19.2 |
| Uniform | 5 | 149.7 | 178.1 | 7.4 | 33.7 |
| Uniform | 10 | 416.9 | 516.6 | 7.1 | 60.7 |

Both complete pairs passed every daily reopen check. Day-ten visible text was 18,231 bytes in the concentrated pair and 18,343 bytes in the uniform pair. Plain Dialog accounted for 64% and 81%, respectively, of the corresponding Automerge site footprint. The additional site growth for the collaborative representation was 204.7 MB and 99.7 MB. These are differences between implementations on this trace. The benchmark does not attribute that difference to individual storage objects or save stages.

[Daily matched results for both backends](matched-results.csv)

## Save latency after the write-path changes

Each scenario repeated the ten-workday matched benchmark after changing branch hydration and publication. Seed 731 sets the same sequence of random editing choices. Generated identities and merge ordering can vary between runs. Within each run, the plain backend replays the exact text of each completed Automerge save. The timings below cover the last 200 saves in each run.

| Editing pattern | Backend | Prior median | Updated median | Prior p95 | Updated p95 |
| --- | --- | ---: | ---: | ---: | ---: |
| Concentrated | Automerge | 43.0 ms | 26.2 ms | 380.5 ms | 156.1 ms |
| Concentrated | Plain Dialog | 6.8 ms | 7.9 ms | 13.1 ms | 12.7 ms |
| Uniform | Automerge | 45.9 ms | 24.4 ms | 60.7 ms | 39.8 ms |
| Uniform | Plain Dialog | 4.0 ms | 3.9 ms | 7.1 ms | 7.9 ms |

The revised path scans one document’s change facts on its branch and authenticates the dependency chain from the claimed heads. A local replica that already contains every head skips reconstructing each change to check local presence. When local and branch heads match, editing and change extraction use the loaded document directly. A divergent frontier still uses the branch-restricted fork. The cell write and branch publication keep their original ordering.

Each full workload passed the daily checks for heads and content after reopen. The native document suite passed 49 tests, the CLI document group passed 35, and the extended ten-replica fuzz test passed 128 seeds at 100 edits each.

[Earlier matched timings](matched-results.csv) and [updated daily timings](save-latency-results.csv).

A second complete run of the concentrated scenario measured 173.8 ms at day-ten p95. Both updated runs and their plain Dialog controls appear in the daily CSV. The document crate also compiled for wasm32-unknown-unknown. Browser and hosted MCP latency were outside this measurement.

## Profiling the busy paragraph

On the last day of the concentrated workload, 94 of the 200 saves targeted the busy paragraph. Elapsed-time probes around eight stages recorded the following mean milliseconds per busy-paragraph save. These are matched stage means. The p95 measurements below come from separate uninstrumented runs and cover all 200 saves on that day. Instrumentation was removed for those runs.

| Stage | Before (ms) | After (ms) |
| --- | ---: | ---: |
| Open and validate the branch history | 13.74 | 15.62 |
| Load the local cell and read heads | 8.41 | 9.51 |
| Apply the identified edit | 89.87 | 30.69 |
| Serialize for the size check | 0.98 | 1.05 |
| Persist the cell | 2.08 | 2.48 |
| Normalize merged heads | 28.54 | 0.02 |
| Publish the branch transaction | 6.22 | 7.96 |
| Read the resulting text | 0.13 | 0.14 |

The previous implementation forked a historical document to remove redundant heads, which materialized and applied the reachable changes. The new implementation checks current heads first and otherwise follows change dependency metadata. Identified edits made at current heads can run directly with the deterministic request actor. Stale requests still use their precise historical base so that retries on different replicas produce the same change hash.

| Pattern | Run | Prior Automerge p95 | Updated Automerge p95 | Updated plain Dialog p95 |
| --- | ---: | ---: | ---: | ---: |
| Concentrated | 1 | 156.1 ms | 72.9 ms | 11.9 ms |
| Uniform | 1 | 39.8 ms | 36.5 ms | 8.2 ms |
| Concentrated | 2 | 173.8 ms | 67.9 ms | 13.5 ms |

The measurements use the same native site workload, host, Cargo test profile, and seed as the previous comparison. Native timing varies between runs. Each plain backend replays the precise merged text from its paired Automerge run.

[Day-ten individual busy-paragraph stage timings](busy-save-profile.csv) and [all daily uninstrumented measurements](save-latency-frontiers.csv).

The individual save at the whole-day p95 in each instrumented run targeted the busy paragraph. In the earlier code it took 159.2 ms, including 99.5 ms applying the edit and 29.1 ms normalizing the merged heads. With the updated code it took 86.5 ms, including 48.7 ms and 0.04 ms respectively.

## Reusing the version observed by concurrent writers

The seed-731 concentrated workload on `a49f39d821` produced 94 saves to the first paragraph on day ten. Only 20 saves still had that paragraph's current heads. For the other 74, one to six edits to the paragraph had already landed in the same round. The following means come from a single instrumented run on arm64 macOS 27.0.1, Rust 1.99.1, using the repository Cargo test profile.

| Original base on the busy paragraph | Saves | Construct historical fork | Apply and commit edit | Merge into current document | Entire save |
| --- | ---: | ---: | ---: | ---: | ---: |
| Current | 20 | — | 1.32 ms | — | 35.15 ms |
| Stale | 74 | 29.73 ms | 1.92 ms | 2.68 ms | 67.59 ms |

The construction timer includes testing the current heads and calling `fork_at`. The current-base edit timer also includes testing the heads and switching the actor. The entire save additionally includes branch validation and persistence. [Stage timings for all 200 day-ten saves](stale-edit-profile.csv)

The change in `489f0d7b38` retains the serialized cell buffer already read for an identified edit when its heads exactly match the requested version. A later stale edit first validates its heads against the branch-visible document. If the same heads and format are cached, it loads those bytes, applies the gesture with its deterministic actor, and merges the result. On a miss it reconstructs the historical fork. The process retains up to 16 buffers of at most 256 KiB each. Cells with queued dependencies or more than 32 heads bypass admission. Restarting a process clears the cache. Separate CLI processes therefore cannot share a warmed base.

Day-ten p95 from fresh, uninstrumented ten-workday runs follows. Both revisions used the same host, Cargo test profile and seed. Each Automerge run has its own exact-text replay on a fresh plain Dialog site. The percentage change compares Automerge to its pre-cache measurement. The daily checkpoint reads verified all twelve blocks after reopening each site.

| Pattern | Run | Automerge before | Automerge after | Change | Plain Dialog before | Plain Dialog after |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Concentrated | 1 | 66.7 ms | 46.5 ms | -30.3% | 14.5 ms | 14.5 ms |
| Concentrated | 2 | 71.9 ms | 49.1 ms | -31.7% | 13.9 ms | 14.4 ms |
| Uniform | 1 | 17.2 ms | 19.2 ms | +11.5% | 6.5 ms | 11.8 ms |
| Uniform | 2 | 23.1 ms | 18.8 ms | -18.5% | 9.3 ms | 8.3 ms |

[All daily matched measurements](save-latency-cached-bases.csv). The 51 native document tests include a regression comparing a cold fork with a cached retry, verifying identical change hashes and rejecting heads absent from the receiving document. The ten-replica fuzz test passed 128 seeds of 100 edits and a 2,000-edit history at seed 731. The native site workload exercises the cache across saves in one process. Browser and hosted MCP round-trip latency remain unmeasured.
