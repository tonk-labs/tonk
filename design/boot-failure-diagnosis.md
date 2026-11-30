# People see a loader or a black screen and nobody can tell why

**Phase:** Diagnosing

This is a working title. It names the symptom, not the problem.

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

Not yet stated.

## Approach

Not yet chosen.
