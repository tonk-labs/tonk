# Journal: boot failure diagnosis

## Reflective inquiry

|  | Understanding | Activity |
|---|---|---|
| **Status** | Reports are second-hand; there is no list of cases. Nobody who reported one used `/doctor`, and using it means navigating away from the failure. The codebase already has `/doctor`, `/api/health`, a service-worker log ring, a boot watchdog and a panic event. The build has content hashes but no git commit. | Describing. |
| **Agenda** | What a report has to contain for a failure to be diagnosed: what would the maintainer look at first? Whether the `/doctor` bundle has that (it is an opinion that it does not). Which cases exist (build, surface, loader or black). | Gather the reported cases, then diagnose: feature to problem. |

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

## 2026-11-30, Describing: why `/doctor` did not help

**Asked.** Did anyone who reported a failure open `/doctor`, and if so what
was missing? Answer: nobody used it. Needing to know the route exists is a
flaw, and so is having to navigate away from the failure to reach it. It
should be simpler than that, and it does not really help with diagnostics
anyway.

**Learned.** Two separate claims came out of that answer, and they are
different kinds of claim:

- *Reach.* Evidence that is only collected when someone knows to ask for it,
  on a different page from the failure, is collected too late and too rarely.
  The navigation part is a fact: a new document replaces the one that failed.
  This points at the cause behind "nobody knows why": evidence has to be
  taken at the moment and in the place of the failure, without the person
  knowing anything.
- *Content.* "It does not really help" is an opinion so far. No failure has
  been looked at through `/doctor`, so nothing has tested it. It is the claim
  that decides whether a better reach for the same bundle would be enough, or
  whether the content is wrong too.

"It should be simpler" is a remedy, not a problem. It goes into the
direction phase as a criterion, not into the problem statement.

**Decided.** Not decided. Next: what a report has to contain, worked out
from one concrete failure rather than in the abstract.
