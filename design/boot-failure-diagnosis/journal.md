# Journal: boot failure diagnosis

## Reflective inquiry

|  | Understanding | Activity |
|---|---|---|
| **Status** | Reports are second-hand; there is no list of cases. The codebase already has `/doctor`, `/api/health`, a service-worker log ring, a boot watchdog and a panic event. The build has content hashes but no git commit. | Describing. |
| **Agenda** | Why the existing `/doctor` has not answered these reports: nobody opened it, it was unreachable, or what it captured missed the cause. Which cases exist (build, surface, loader or black). | Gather the reported cases, then diagnose: feature to problem. |

## 2026-11-30, Describing: from "we need diagnostics" to what is there

**Asked.** Nothing yet. The topic opened from the maintainer's request.

**Learned.** The request takes for granted that nothing can be diagnosed
today, but a fair amount of diagnostic tooling already exists (see the
description). That moves the question from "how do we capture state" to "why
did what we capture not help". Two parts of the request clash with commitments
already made:

- Sending full state automatically on an unhandled exception contradicts
  `docs/telemetry.md`, which promises never to send raw error messages, route
  parameters or identifiers. One of the two has to give, or the report has to
  be something other than full state.
- "Reproduce from the report" assumes the state that matters can be shipped.
  In a local-first app that state lives in the person's browser storage
  (keys, spaces, caches) and is private by design. What a report needs for
  reproduction is an open question, not a given.

The boot watchdog reloads the page silently, which wipes the page console of
the boot that failed. That may be part of why nobody knows what happened (a
hypothesis, `claims.md`).

**Decided.** Not decided. Next: the reported cases, and whether `/doctor` was
used in any of them.
