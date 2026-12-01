# Direction: boot failure diagnosis

**Decision:** how a failure's cause gets recorded, kept and brought to us.

**For:** when the app stops working, nobody can find out why. (1) What is
collected does not identify the cause; (2) what is collected does not reach
us. (Full statement in `../boot-failure-diagnosis.md`.)

Markers: none is neutral, 🟡 a challenge, 🔴 blocking or fails the problem,
🟢 particularly good. `?` is an open question.

| criterion \ approach | Status quo: worker log ring, `/api/health`, `/doctor` | A. Persist the ring: the JS glue writes its log ring to IndexedDB, the build stamps its commit | B. Spans as the contract: code emits `tracing` spans with fields; a collector layer forwards records to the JS glue, which persists a bounded window | C. Diagnostics as facts: events written into a dialog branch that syncs to us |
|---|---|---|---|---|
| records the change that preceded a failure, with the identifiers a test needs (cause 1) | 🔴 free text from 681 `log!` calls; no heads, blocks or timings as fields | 🔴 same free text, kept longer | 🟢 a pull, a fetch, an install is a span with its fields (mode, heads, block, duration, outcome) | as B for what is emitted |
| sees changes made with no page open | in the worker, in memory | 🟢 the worker writes it | 🟢 the worker writes it | 🟢 the worker writes it |
| survives a reload and a worker restart | 🔴 in memory only | 🟢 IndexedDB | 🟢 IndexedDB | 🟢 in the replica |
| keeps working when the observed code fails (failure independence) | 🟢 JS glue answers without the Wasm | 🟢 JS glue owns the store | the layer is in the Wasm and stops with it; the JS glue owns the store and records the Wasm's own failure, as `workerHealth` does now | 🔴 written through dialog, the system whose pulls and fetches fail; a broken replica cannot record that it broke |
| app and tool change without changing each other (change independence) | 🟡 the ring reads whatever is logged; meaning is in the text | 🟡 as status quo | 🟢 the fixed thing is the span model of the `tracing` crate, owned by neither side; a new step is a new span, the collector is unchanged. Precedent: `dialog-perf`'s `CountingLayer` reads dialog's spans without dialog knowing it | 🟡 a schema of diagnostic concepts both sides must agree on |
| console noise | 🔴 every request logged | 🔴 unchanged | 🟢 levels and targets filter what reaches the console; the rest goes only to the collector | unchanged unless `log!` is also replaced |
| ties a report to the source that ran | 🔴 content hashes only | 🟢 commit stamped | 🟢 commit stamped, and on every record | 🟢 commit stamped |
| gets the report to us (cause 2) | 🔴 hidden route, copy by hand | ? needs a report path; not part of this approach | ? needs a report path; the collector can see a span open too long and ask the page to offer one | 🟢 sync carries it, when sync works; 🔴 when sync is what failed |
| keeps private data out | 🟡 free text, filtered best effort | 🟡 as status quo | 🟡 fields are named and typed, so a field can be allowed or refused by name; needs a rule that fields hold identifiers, never values | 🟡 as B, and it lands in a space others read |
| cost | none | small | 🟡 instrumenting tonk's pull, fetch, boot and install paths; per-event cost in the worker, under the perf gates; batching across the Wasm boundary | 🟡 a schema, a branch, its sync |

## Scope

- Not decided here: where a report is sent and who can read it. That is the
  delivery half of the problem and needs its own row set once a recording
  approach is chosen. It collides with `docs/telemetry.md`, which promises
  never to send raw error messages or identifiers.
- Rendering failures (views, rules) likely need source that is space data.
  This direction covers boot and sync first, where one diagnosed case
  needed no content.

## Agent's opinion (2026-12-01)

B for recording, with A's commit stamp, and the persistence in the JS glue
rather than the Wasm. It is the only column that fixes cause 1, it meets
both meanings of independence, and the contract already exists and is
already used this way in this codebase. It does nothing for cause 2 on its
own; delivery is the next decision. Weakest point: it is only as good as the
spans someone remembers to add, and nothing yet would tell us a path went
uninstrumented.
