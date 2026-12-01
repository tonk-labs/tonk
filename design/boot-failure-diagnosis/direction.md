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
| sees failures in the page (the boot shell before any Wasm, the UI Wasm, a black screen with `<tonk-site>` mounted) | 🔴 the ring is the worker's; the page console is lost on reload | 🔴 worker only | 🟡 as first proposed, worker only. Extended (maintainer, 2026-12-01): the page records too, through the same span model in its Wasm and plain events from the boot shell script before the Wasm loads, into the same origin's IndexedDB store | 🔴 the page writes nothing to the replica before the Wasm runs |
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

B for recording, extended to the page as the maintainer pointed out, with A's commit stamp, and the persistence in the JS glue
rather than the Wasm. It is the only column that fixes cause 1, it meets
both meanings of independence, and the contract already exists and is
already used this way in this codebase. It does nothing for cause 2 on its
own; delivery is the next decision. Weakest point: it is only as good as the
spans someone remembers to add, and nothing yet would tell us a path went
uninstrumented.

# Direction: delivering a report

**Decision:** how a failure's record reaches us, and who is asked first.

**For:** cause (2), what is collected does not reach us.

What the maintainer has set (opinions, 2026-12-01): no address to learn and
no navigation away from the failure; when something takes long, the app
offers a report on its own.

| criterion \ approach | Status quo: `/doctor`, copy by hand | D. Offer in place, send to us: the page offers "report", plain JS shows what will be sent, sends it to an endpoint we run | E. Offer in place, file it in our tracker: the report becomes a bug in tonk-team through the person's own access | F. Offer in place, hand it over: the page puts the report on the clipboard or in a file for the person to send |
|---|---|---|---|---|
| no address to learn, no navigation away | 🔴 | 🟢 | 🟢 | 🟢 |
| offered when something takes long, without being asked | 🔴 | 🟢 shown by the boot shell or page when a recorded span stays open past its bound | as D | as D |
| works when the app is what failed (no Wasm, no sync) | 🟢 | 🟢 if the offer and the send are plain JS beside the boot shell | 🔴 needs sync and access to tonk-team, which is what may have failed | 🟢 |
| reaches us without the person doing more | 🔴 | 🟢 one click | 🟢 for team members; 🔴 for anyone not in tonk-team | 🔴 they still have to send it |
| the person sees and agrees to what leaves the device | 🟡 they copy it themselves | ? shown before sending; needs a rule for what may be in it | ? | 🟢 |
| fits `docs/telemetry.md` ("raw error messages are never sent") | 🟢 nothing is sent | 🔴 as written today; needs the policy to change for reports a person chooses to send, or the report to hold only identifiers | 🟡 the person files it, like any bug | 🟢 |
| what "takes long" means per change (boot, worker update, pull, fetch) | n/a | ? bounds not chosen; the boot watchdog's 30 s stall is the one that exists | ? | ? |
| cost | none | 🟡 an endpoint, storage, access to reports, retention | 🟡 small, reuses the tracker | small |
