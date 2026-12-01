# When the app stops working, the cause is neither recorded nor reported

**Phase:** Designing

## Description

People keep reporting that the web app sometimes stays on the loading pulse,
or shows a black screen, and does not recover. The maintainer says that nobody
on the team can tell why it happens or how to reproduce it, and that the
console is too noisy to learn anything from. The request came in as features:
a full-state diagnostic report that can be used to reproduce and fix the
problem, carrying the git commit and the service-worker state, captured and
sent automatically on any unhandled exception, plus a quieter console.

What the code already has (facts, see `boot-failure-diagnosis/claims.md`):

- `/doctor` is a diagnostic route that runs without the UI Wasm or a ready
  service worker. It has a "Copy debug bundle for agent" button. The bundle
  holds worker health, the build, account, profile, operator and storage
  details, and the last 200 service-worker log lines. By its own description
  it does not capture the page console or server logs.
- The service worker keeps a ring of its last 5000 log lines and answers
  `GET /api/health` without the Wasm worker.
- A boot watchdog reloads the page once after 30 seconds with no sign of life,
  and after a second stall it shows a failure line instead.
- The build is identified by content hashes (`BUILD_ID`, `PAGE_BUILD` in
  `version.json`). No git commit is stamped anywhere.
- A Wasm panic in the UI sends PostHog a `panic` event that carries only the
  source location. `docs/telemetry.md` promises that raw error messages are
  never sent.

The tracker in tonk-team already lists several separate loading-screen causes, fixed and open (BUG-210, 211, 212, 213, 215, 216). Nobody who reported a failure used `/doctor`. The maintainer says people describe failures as "it worked, then it stopped".

Not known yet: how many reports there were, from which builds and surfaces,
whether they were the loader, the black screen or both, and whether anyone who
reported one opened `/doctor`.

## Problem

When the app stops working for someone (a loader that never clears, a
black screen), nobody can find out why, so the failure cannot be turned into
a failing test and stays unfixed. Two things cause this, and both hold:

1. **What is collected does not identify the cause.** Failures follow a
   change of state (a deploy, a service-worker update, a pull), sometimes
   while no page is open. What happened during that change is either not
   recorded, kept only in memory that the reload or worker restart which
   follows discards, or recorded without the identifiers (the commits that
   ran, the heads before and after, the blocks fetched and how long they
   took) that tie it to the source and let it be reproduced.
2. **What is collected does not reach us.** Getting it to us takes the
   person knowing a hidden route, leaving the failing page for it, copying
   text and sending it through a channel of their own. Nobody has done it.


## Approach

Strategy, decided 2026-12-01 (see `boot-failure-diagnosis/direction.md`):

- **Recording.** Code emits `tracing` spans and events with named fields for
  the changes that precede failures (boot, worker install and activation,
  pull, block fetch) in both the service worker and the page. A collector,
  which knows nothing of what the spans mean, forwards them to plain
  JavaScript that keeps a bounded window in the origin's IndexedDB, so it
  survives reloads, worker restarts and a Wasm that fails to start. The boot
  shell writes plain events before any Wasm exists. Every record carries the
  git commit of tonk and dialog that ran. The console shows warnings and
  errors; everything else goes only to the collector.
- **Delivery.** In place, one click: the app offers "report" where the
  failure is, and on its own when a recorded change stays open past its
  bound. The person sees that a report is being sent and sends it with one
  click; nothing is sent without that click, and nothing is copied by hand.
  It goes to an endpoint we run, in plain JavaScript, so it works when the
  Wasm or sync is what failed.

Open, for the design phase: what a report may contain and how that squares
with `docs/telemetry.md`; where the endpoint lives, who reads reports and
for how long; the bound for each kind of change; how an uninstrumented path
is noticed.
