# Journal: boot failure diagnosis

## Reflective inquiry

|  | Understanding | Activity |
|---|---|---|
| **Status** | Nobody used `/doctor`; using it means navigating away. The first things wanted from a report are the git commit and the active service worker; the commit is not recorded anywhere. Loading screens have several known causes in the tracker, one of them still open (BUG-215). People describe failures as a transition ("it worked, then it stopped"). | Diagnosing: from the requested features to the problem. |
| **Agenda** | What state reproducing a failure actually needs: content-free identifiers, or the person's data? Eileen's reports (not found in the replica this session reads). Whether a timeline of transitions explains cases a snapshot cannot. | Test the reproduction hypothesis against the pull case; then draft the problem statement. |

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

## 2026-11-30, Diagnosing: what a report needs

**Asked.** For one real failure, what would you look at first? Answer: the
git commit of the deployed build and which service worker was active. Also:
reporting should be one click, not "go to `/doctor`, copy, and send it to us
somehow". Eileen has reported several issues in tonk-team since Friday; the
maintainer suspects she ran a build older than the fix for a pull that
adopted a new root without replicating it, which caused a loading screen.
People say "it worked, then it stopped", and nobody can say what happened in
between. Service-worker updates and pulls go wrong often enough that slow ones
could be watched, with a report button offered when one takes too long. What
`/doctor` captures holds no state, so an agent can only guess from the log.

**Learned.**

- The commit is not in the build at all (fact). The active worker's build hash
  is in `/api/health`, but nothing maps a hash back to a commit.
- "It worked, then it stopped" changes what a report is. A failure that
  follows a transition (a deploy, a worker update, a pull) is explained by
  what happened during the transition, and a snapshot taken afterwards does
  not have that. So the question is not only what a report contains but over
  what time span. This is a hypothesis in the ledger, not yet a fact.
- The tracker already holds at least six loading-screen causes, fixed and
  open (BUG-210, 211, 212, 213, 215, 216). "The loading screen" is not one
  bug. BUG-215 (remote block fetches have no timeout) is still open and would
  produce exactly a loader that never clears.
- "Report by click" and "watch slow transitions and offer a button" are
  remedies. Recorded as candidate approaches for the direction phase. The
  need underneath them is that a report must cost the person nothing to send
  and must not depend on them knowing anything.
- "No state, so no reproduction" mixes two things. The person's data is
  private and cannot be shipped. But the pull failure may depend only on its
  shape: which revisions, which roots, which blocks were missing, how long
  each step took. Those are identifiers and timings, not content. If that
  holds, a report can be reproducible without carrying private data. Open
  hypothesis.
- Eileen's reports since Friday are not in the tonk-team replica this
  session reads through the Tonk connection. Its newest activity before today
  is 2026-11-26, and her only bugs there are from September (BUG-112, 117,
  118). Either the reports live somewhere else or this replica is behind.

**Decided.** Not decided. Backtracked nothing; moved from Describing to
Diagnosing because the requested features are now being traced to the need
under them.
