# Journal: boot failure diagnosis

## Reflective inquiry

|  | Understanding | Activity |
|---|---|---|
| **Status** | Problem stated. Direction decided: spans recorded in worker and page into a JS-owned persistent store; one-click, in-place report to an endpoint we run, offered proactively on long changes. | Directing done; Designing next. |
| **Agenda** | How a report is authorized when the worker's Wasm is what failed, and whether people without an account can report (`design-report-destination.md`). Email in reports. Bounds per change. Uninstrumented paths. | Designing: destination. |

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

## 2026-11-30, Diagnosing: what makes a report reproducible

**Asked.** Could the pull-adopted-root failure be rebuilt from content-free
identifiers? Answer: the report is for an agent to turn into a test case and
then fix, so it should hold whatever that takes.

**Learned.**

- That answer gives a success criterion: a report is good enough when an
  agent can write a failing test from it. It does not say what the contents
  are, so the agent worked that out from the one fixed case, dialog-db#861.
  Its test needed the operation sequence, the download mode, whether one leaf
  was held locally, that a commit then waited on the remote, and the history
  length. It recreates the layout from a seed, without any of the person's
  data. So for this case a reproducible report holds identifiers, the
  sequence of operations and their timings, not content. One case is not a
  rule; the general claim stays a hypothesis.
- A report built from that case would have to record, as they happen and
  outside memory that a reload clears: the tonk and dialog commits; each
  service-worker install, activation and update; each pull with its mode and
  the heads before and after; each remote block fetch with what it was for,
  how long it took and how it ended; and whether a read was answered locally
  or went to the remote. Today none of those are recorded in a form that
  survives the reload (the worker's log ring has some of it, in memory, as
  free text).
- A contradiction with the maintainer's hypothesis about Eileen: the #861
  fix landed in dialog on 2026-11-24, but tonk `main` still pins dialog
  `875cc7f` (v0.5.0, 2026-11-19). If production deploys from `main`, no one
  has the fix yet, so "her build predated it" would be true of everyone,
  and does not single her out.
- Combined with BUG-215 (remote block fetches have no timeout), #861 alone
  gives a path to a loader that never clears: the first commit after a pull
  waits on the remote, and a stalled connection never answers. Hypothesis,
  not tested.

Draft problem statement, for the maintainer to cut:

> When the app stops working for someone (a loader that never clears, a
> black screen), nobody can find out why. Failures follow a change of state
> (a deploy, a service-worker update, a pull), and what happened during that
> change is either not recorded, recorded only in memory that the reload or
> worker restart which follows discards, or recorded without the identifiers
> that tie it to the source that ran. What does survive reaches us only if
> the person knows a hidden route and copies it to us by hand, which nobody
> has done. So these failures cannot be turned into a failing test, and stay
> unfixed.

**Decided.** Not decided. The draft goes to the maintainer before it goes
into the top story.

## 2026-11-30, Diagnosing: correction on which fix is deployed

**Asked.** The maintainer: production deploys from tags, release candidates
to staging; `main` is the same as stable or a little ahead; they are sure the
fix has been out for some time.

**Learned.** The check was redone against the tags. `v0.9.4` (the newest
release) is `d84507d`, one CLI commit behind `main`, and both pin dialog
`875cc7f` (v0.5.0). So
#861 is in no production build: that part holds. But the agent matched the
maintainer's description to #861 by guessing, and the match is poor. #861 is
about the first commit after a pull waiting on the remote. "A pull adopted
a new root without replicating anything" sounds like an earlier fix, and
0.4.0 has two candidates (see the ledger). Both claims can be true: the fix
they mean is out, and #861 is not.

Answering "did this person's build have that fix?" took reading tags, pins
and changelogs across two repositories, and still needed the maintainer to
say which fix was meant. A report that names the tonk and dialog commits
would make it one lookup. That is evidence for the problem statement, not
just for the feature.

**Decided.** Not decided.

## 2026-11-30, Diagnosing: the case that was diagnosed

**Asked.** Which fix did you mean? Answer: the pull that says how much to
download. A passive observer's tonk adopted a new root while its tab was
closed; loading it then sat on the loader, because answering the query
meant downloading every block. Fixed by a coordinated dialog and tonk
change: the pull now brings the ranges held locally before it adopts the
head, so the same view renders even offline.

**Learned.**

- This is the one loading-screen case with a known cause, and it fits the
  shape the topic has been circling: a change of state (a pull adopting a
  head) leaves the replica in a state the next boot cannot serve quickly.
  "It worked, then it stopped" is literal here.
- The change happened with no tab open. No page could have seen it; only the
  service worker was there, and its log is in memory and gone when the worker
  stops. So a report taken when the person next opens the app, even an
  automatic one, would have found the symptom and none of the cause. What
  made this case diagnosable was knowing the design, not any evidence.
- The fix is in the worker's background sync (`pull_through_moved_head`
  takes `QueriedRanges`). Other worker paths still pull with
  `MinimalRanges`: the `/sync/pull` route the account flows call, the content
  pull on mount, join, publication. Whether any of them hits a space the
  device has read is not checked. If one does, the original failure can still
  happen, and nothing would record that it did. Hypothesis in the ledger,
  with the locations; not this topic's to fix, but it is the kind of case a
  report must be able to show.
- The earlier contradiction resolves: the fix meant is in dialog 0.4.0 and
  deployed; #861, the follow-up gap in the same mode, is not.

**Decided.** Not decided. The draft problem statement is still waiting on
the maintainer.

## 2026-11-30, Delimiting to Directing: the problem, and a first approach

**Asked.** Does the draft problem statement hold? Answer: both things are
true. We do not collect what would make the issue simple to identify, and we
do not offer a simple way to report and share what is collected. The
maintainer also asked for the `MinimalRanges` paths to be filed (done:
BUG-375), and proposed an approach: a diagnostics collector as a separate
component. The service worker dispatches events, perhaps over a
`BroadcastChannel` the collector listens on, or some other mechanism. The
collector persists a window of the log, so it can detect problems and report
them across reloads.

**Learned.**

- The problem has two causes that can be solved separately: content (what is
  recorded) and delivery (how it reaches us). An approach can be strong on
  one and do nothing for the other, so the matrix needs a row for each.
- The proposal's transport clashes with the one diagnosed case. A
  `BroadcastChannel` delivers only to contexts open at that moment. The
  passive pull ran with no tab open, so a collector that lives in a page and
  listens on a channel would have missed it, exactly as today's tools did.
  The collector being a separate *component* (one role: record and keep)
  does not clash with anything; the collector being a separate *listener in
  a page* does. These are two different claims folded into one idea.
- So the open question for this approach is where the collector runs and
  where it writes, such that it sees what the service worker does with no
  page open and keeps it past the worker's restart.

**Decided.** The problem statement, as written in the top story. Phase moves
to Directing.

## 2026-12-01, Directing: what "independent" means

**Asked.** Where does the collector run, so it sees the worker with no page
open? Answer: not necessarily a page listener. The point is that the
diagnostic tool is independent of the code it observes, so changes to one do
not leak into the other.

**Learned.**

- That is a criterion, not an approach: it goes into the matrix as a row
  (the tool and the app change without changing each other). It is about
  simplicity in the strict sense: diagnostics braided into app code means a
  change to either has to consider both.
- "Independent" carries two meanings, and they need separate rows:
  - *Change independence*: either side can change without the other
    changing. This is what the maintainer said.
  - *Failure independence*: the tool keeps working when the observed code
    fails. Not said, but required by the problem: a worker whose Wasm does
    not start is one of the failures to report, and a collector inside that
    Wasm stops with it (fact, ledger). `/doctor` and `/api/health` were built
    for exactly this reason.
- There is a limit on change independence. What identifies a failure (the
  heads a pull moved between, the blocks it fetched, how long each took) is
  known only inside the code doing it, so that code has to say it. The
  collector can be independent; the saying cannot. What can be held fixed is
  the thing between them, so the question becomes what that is and who owns
  it. Hypothesis in the ledger.

**Decided.** Not decided.

## 2026-12-01, Directing: the first matrix

**Asked.** What should be fixed between the app and the collector? The
maintainer asked for the agent's recommendation instead.

**Learned.** The codebase already holds most of an answer. Dialog emits
`tracing` spans on its commit, settle and rule paths; the service worker
installs a `tracing_subscriber`; `dialog-perf` reads dialog's spans through a
layer dialog knows nothing about. Tonk's own code emits no `tracing` at all
and logs 681 free-text lines, which is both the console noise and the reason
the log cannot be turned into a test. Three approaches went into
`direction.md` against the status quo.

**Decided.** Not decided. The agent's opinion (B, recorded as an opinion in
the matrix and the ledger) waits on the maintainer. Note that the
recommendation came from the agent before the maintainer offered a second
approach of their own.

## 2026-12-01, Directing: the page, and delivery

**Asked.** Is anything missing from the recording option, and is an
uninstrumented path acceptable? Answer: the option is fine, but the main
page must record too, or failures there are missed. Reporting must not need
an address users have to learn, and when things take long the app should
propose a report itself.

**Learned.**

- The page gap is real, and it lands on the black screen: if a black screen
  is the app mounted and rendering nothing (open hypothesis), it is a page
  failure a worker-only recorder never sees. Both the page and the worker
  write to one same-origin store; the boot shell writes plain events before
  any Wasm exists. Column B is extended to say so.
- The delivery half now has its own matrix. The maintainer's two
  requirements rule out the status quo and nothing else. What separates the
  remaining columns is the destination: our endpoint (D), our tracker (E) or
  the person's hands (F). E fails when sync is what broke; F still makes the
  person do the sending; D collides with the telemetry promise.
- The question about uninstrumented paths was not answered. It stays on the
  ledger as the weak point of B.

**Decided.** Recording: B extended to the page is the working direction,
agreed by the maintainer as "a fine option". Not final until delivery is
chosen, since the two meet in what a report may contain.

## 2026-12-01, Directing: delivery decided

**Asked.** Where should a report go, and who reports? Answer: one-click
submit; not something that happens behind the scenes, and not something the
person copies and pastes somewhere.

**Learned.** That rules out F (hand it over) and any silent automatic send.
It leaves D and E. E fails exactly when sync is what broke and reaches only
tonk-team members, so D, an endpoint we run, is what is left. The answer
also settles part of the telemetry conflict: a report is something the
person sees and chooses to send, which is a different thing from analytics
collected in the background. Whether that difference lets a report carry
what `docs/telemetry.md` says is never sent is not settled.

**Decided.** Direction: recording by spans in worker and page into a
JS-owned store (B, extended), delivery by an in-place one-click report to an
endpoint we run (D). Written into the Approach of the top story. Decided on
the maintainer's requirements (opinions) and the matrix; it rests on the open
hypotheses that boot and sync failures reproduce from identifiers and
timings, and that span cost passes the perf gates.

## 2026-12-01, Designing: what a report carries

**Asked.** May a report carry the identifiers that `docs/telemetry.md`
says analytics never sends? Answer: yes, as `/doctor` does, and the
submission form says they will be included.

**Learned.** `/doctor` keeps fields by allowlist, redacts secret-named keys
and never copies error bodies. That carries over to spans directly: an
allowlist of field names, held by the collector. It errs toward sending too
little, which is the safer failure. `/doctor` includes email and display
name; a test does not need them, so whether a report does is left open.

**Decided.** Report contents, in `design-report-contents.md`. The telemetry
document gets a section for person-sent reports rather than an exception
to its analytics promise.

## 2026-12-01, Designing: where reports land

**Asked.** Where do reports land and who reads them? Answer: a new space
for user reports, delegated to our service DIDs; a capability for registered
accounts to report an issue; the provider attaches the report as an asset
and creates an issue linking to it.

**Learned.**

- It meets the success criterion directly: an agent reads a tonk space as
  this topic read tonk-team. It keeps reporters apart, since they invoke a
  capability and never hold the space. And it builds on blobs, the issue
  library and the command model, which all exist.
- It clashes with an earlier decision. Delivery was to work when the Wasm or
  sync is what failed. Sync is fine (the service writes the space). The
  Wasm is not: an invocation signed by the account needs the account's keys,
  which the worker's Wasm holds. The failures that most need reporting, a
  worker that never starts, are the ones that could not be sent. Hypothesis
  until checked that the JS glue cannot sign today.
- "Registered accounts" leaves out people without one and every failure
  before registration (first boot, onboarding). Whether that is acceptable
  is the maintainer's call.
- Two refinements went into the matrix: a narrow report key the JS glue
  holds, delegated by the account while healthy (G1), and an unsigned
  fallback path (G2).

**Decided.** The destination: a reports space, delegated to our service
DIDs, with a report command whose provider stores a blob and creates an
issue. How sending is authorized is not decided.

## 2026-12-07, Designing: explaining a refused request

**Asked.** Show why a request was refused as the chain it travelled, with
the command and its arguments, how the command narrowed at each hop, each
grant's window against the moment of the request, and a fallback for
principals with no name. Make the screen reportable.

**Learned.**

- I had said the refusal does not name the failing link. Too strong: the
  values it carries (expiration, command, audience, certificate) match one
  link in almost every case, if the client still has the chain it sent.
- The client does have it when the answer arrives, and drops it: `exchange`
  in dialog-remote-ucan returns the refusal without the invocation.
- The worker then drops the refusal itself: an expired session reaches the
  page as `UPSTREAM_ERROR` 502.
- A separate time-window board read as disconnected. Windows belong on the
  chain's rows, against one line for the moment of the request.

**Decided.** The data plan in
[plan-refusal-explanations.md](plan-refusal-explanations.md). Sketches F
(whole refusal) and G (report) on the canvas.
