# Journal: concurrent CLI writers

## Reflective inquiry

|  | Understanding | Activity |
|---|---|---|
| **Status** | Local failures have four causes (eval's one try, the fs lock refusing, starvation under retry, cold starts), reproduced from two writers up. Of seven options measured, a queue per branch reaches zero failures fastest. A commit in a process that stays open is ~8 ms against ~36 ms. Writer branches lose read-modify-write updates. | Building the queue; designing the daemon. Approach decided: a queue per branch (an `flock` the daemon and the CLI share), a daemon a command starts, that stays up for warm caches and syncs in the background; the lock alone is the fallback. |
| **Agenda** | The queue for a space's branches landed (#1382), measured at zero failures; the account repository's writers landed too (#1386), guarding no collision the CLI reaches today. The daemon is built (#1388) and keeps the bars. Open: background sync (BUG-372); the CLI's own 15 ms start; pushes and a pull's fetch held under the lock; writes to a second branch while a first is held (a lock order). | Daemon in review (#1388); next, background sync (BUG-372). |

## 2026-11-24, Describing: what is reported and what the code does

**Asked.** Irakli brought the report and three remedies: a shared daemon,
serialized writes, optimistic retry.

**Learned.** The three remedies answer at least two different problems: the
daemon is argued from cold start (a cost), serializing and retrying from
failed writes (a correctness and liveness issue). The failed writes have at
least three local causes in the code, and the cheapest is that `tonk eval`
does not use the retrying transaction dialog already offers. BUG-350 is a
second report of the same symptom, from another project. Tonk already runs a
shared owner process for MCP servers.

**Decided.** Not decided. Next: what was observed, before any remedy is
weighed.

## 2026-11-24, Diagnosing: no more evidence, so reproduce it

**Asked.** What did Gavin's agents see, and on one machine or several?
Irakli: nothing beyond the bugs already found; he believes one machine.

**Learned.** The symptom has to come from our own reproduction. "One
machine" (an opinion, in the ledger) narrows the field but does not remove
the remote: every committing eval still pulls and pushes, and other
members push to the same upstream. Hypotheses, written before any is
chased:

- **H1, one-try commit.** Another process commits between an eval opening
  and publishing; the eval fails with `Version mismatch`, exit 4.
- **H2, lock refusal.** Two publishes overlap on the head cell's lock file;
  the second fails at once with a storage error, exit 4.
- **H3, pull moves the head.** One process's pull-before or push-retry
  moves the local head under another's open eval (H1 by another path; needs
  an upstream).
- **H4, contention at open.** Start-up work that writes (repository
  upgrade, per-branch migration, registry, system key) fails or races
  before the eval's own transaction is reached.

Result template, filled by the research topic: for N concurrent evals
(N = 2, 4, 8, 16), each asserting a distinct fact, with `--no-sync` and
with a local upstream, how many succeed, how many fail by which error
(version mismatch, lock, other), whether every reported success is present
in the final head (no lost write), and the wall time of a cold eval. If
that table were filled we would know which of H1-H4 occur and how often.

**Decided.** Diagnose by experiment before weighing remedies. Phase moves
to Diagnosing.

## 2026-11-24, Diagnosing: the first reproduction

**Asked.** Which of H1-H4 occur on one replica with no upstream?

**Learned.** H1 and H2 both occur from two writers on
([results](../../research/concurrent-cli-writes/results/2026-11-24.md)).
Failures are refusals, not losses. Nothing fails before the commit (H4).
Something unexplained does: under contention a process publishes a head
before its own commit, and some committed revisions are not retained for
checkout (H5, which may bear on BUG-350's "a revision cannot be restored").
A cold eval of an empty space takes 31 ms, so the daemon's cold-start
argument has no evidence yet; it would need a realistic space to make it.

**Decided.** The local cause is that a lost race is a failure the agent
sees, whether lost at the version check or at the lock. Not decided: what
the eval should do instead, which turns on what its write means.

## 2026-11-24, Diagnosing: is 31 ms a lot, and does retry starve

**Asked.** Irakli: 31 ms is a lot. Compared to what? Not yet answered.
Irakli: a daemon serializes, but under retry a writer that commits more
may lose every time.

**Learned.** Of a cold eval's ~25 ms, ~4 ms is the process start that a
daemon's client still pays. The starvation hypothesis holds at saturation:
retried, a 220 ms eval never landed in 64 attempts against 8 back-to-back
writers; queued it landed first time. I had said the two meet "the same
lost race"; that was wrong, a queue guarantees progress and retry does
not. The queue that did it is a `flock` around the CLI: serializing does
not need a daemon. Under a queue on one machine no write loses a race, so
the apply-or-rerun question only remains for the remote head.

**Decided.** Not decided. Open: whether agents reach saturation; which
budget 25 ms is measured against; whether the remote head is in scope.

## 2026-11-24, Diagnosing: warm caches are wanted regardless

**Asked.** Irakli, on being asked what 31 ms is compared to: in the browser a
commit is 20-30 ms while the service worker is cold and under 5 ms once
its caches are warm; writes usually hit the same subtree; the CLI should
get the same. Whether that is how this issue is addressed is a separate
question.

**Learned.** The comparison was there all along: a warm commit. I had
argued cold start lies outside the race window; that is only half true,
since cold caches slow the evaluation inside the window as well, so warm
caches cut lost races, starvation and queue waits too. Re-litigating
whether warm caches help was not useful; the evidence for it is the
browser's.

**Decided.** Keeping caches warm across CLI commands is an objective of its
own (Irakli). This topic still decides how concurrent writes are handled;
warm caches are one input to it, not the answer to it by default.

## 2026-11-24, Diagnosing: scope, and Chronicle as a second backend

**Asked.** Scope? Irakli: the local problem now; the remote one later and
separately, likely with work on the remote target itself. Irakli: measure
the same races on dialog-chronicle, which handles writers differently from
the block store and may argue against a daemon.

**Learned.** At tonk's pinned dialog, Chronicle waits on its file's turn
lock and reports a moved head as a version mismatch. Tonk can run on it by
swapping the one storage type (`experiment/chronicle-space`, a worktree
branch kept out of this one).

**Decided.** Scope: writers on one machine, one replica. The remote head
(H3, and BUG-350's swarm sync) is out of this topic.

## 2026-11-24, Diagnosing: sync apart from writes

**Asked.** Irakli: a separate process (not necessarily a daemon) could
reconcile local changes with the remote, so not every local write is
pushed at once and local writes do not wait on the remote.

**Learned.** Today every committing eval pulls and pushes around its
write, so sync sits on the local write path; taking it off is within the
local scope even though the remote's contention is not. The syncer still
writes the local head when it adopts remote changes, so it is one more
local writer and needs whatever local writers get. tonk-agent-peer's owner
already syncs on its own every 5 s.

**Decided.** Not decided. Candidate for the direction matrix: sync off the
write path, in a process of its own.

## 2026-11-24, Diagnosing: Chronicle on the same races

**Asked.** Does Chronicle, which waits on its file's lock, change the
races?

**Learned.** As predicted: no lock refusals and no missed checkout index
(H2 and H5's symptom gone), version mismatches as before (H1), so failures
at N = 16 fall from 85% to 67% and no further. Starvation under retry and
cold start on an empty space are the same on both. Chronicle answers the
refusal, not the race.

**Decided.** The local causes are now: (1) eval treats a lost race as a
failure, deliberately, so its response describes what it committed; (2)
the fs lock refuses instead of waiting (gone on Chronicle); (3) re-running
a long eval against frequent writers starves it; (4) every command starts
cold, lengthening each eval's window. Next: state the problem.

## 2026-11-25, Directing: try the options

**Asked.** State the problem? Irakli: go ahead and try various options.

**Learned.** Nothing yet; the runs are going.

**Decided.** The agent drafts the problem statement, marked as its own, so
the matrix has something to serve. Options B-E are built as one switch,
`TONK_EVAL_POLICY`, on an experiment branch; F (an owner process) is a
column without a build.

**Backtracked.** None; Delimiting was skipped on the maintainer's call,
and the statement is a draft until he takes it or rewrites it.

## 2026-11-25, Delimiting: the problem and the objective

**Asked.** Who writes the problem statement? Irakli: the agent does. The
objective: local errors to zero.

**Learned.** Zero is a different bar from fewer. A retry with a cap fails
once the cap runs out, which happened at saturation (64 of 64 lost), so
a capped retry cannot meet it on its own; an option meets it only if a
write that keeps losing eventually stops competing.

**Decided.** The problem statement in the topic stands, without the draft
marker. Objective: no local write fails because another overlapped it.
Not yet said: how long a write may wait instead of failing.

## 2026-11-25, Directing: the options measured

**Asked.** Which options reach zero local failures?

**Learned.** [Results](../../research/concurrent-cli-writes/results/2026-11-25.md).
Retry and backoff reach zero for small writes, but spend all 64 tries on a
long eval: they fail the objective. Queue and hybrid reach zero in every
run; queue was as fast or faster everywhere and never retried. A commit in
a process that stays open takes ~8 ms against ~36 ms cold, which bears
out the browser's warm-cache numbers.

**Decided.** Not decided by the maintainer. The matrix points at D, a
local queue, with F (an owner process) as the separate answer to
latency, built on D's ordering rather than instead of it. Open: the
writers that bypass D's lock.

## 2026-11-25, Directing: Irakli's direction

**Asked.** Take the queue? Must every writer go through it?

**Learned.** Irakli's answers, as given:

- Every local writer goes through the same queue, sync included.
- The queue is per branch of a repository, not one lock for everything.
- The queue should also back off.
- The owner process (F) is the right approach: it can schedule sync for
  when local writers recede, and interleave sync with them when they do
  not recede for long.
- Sync fetches without holding the queue, and rebases outside it too, so
  the lock is held only to swap the root.
- An alternative to assess by experiment (G): each writer writes to a
  branch of its own, so writers never meet, and a reconciler keeps merging
  those branches, so no writer waits. More unknowns.

Checked against the ledger:

- A sync that rebases outside the lock and swaps under it is an
  optimistic writer: if a local write lands between the rebase and the
  swap, the rebase is redone. Against busy local writers it can lose
  every time, which is the starvation measured on 2026-11-24.
  "Interleave if they do not recede for long" is the escape: after a
  bound, the sync rebases under the lock. That is hybrid (E) for the
  syncer, which measured well for one loss then queued.
- Backing off inside a queue needs a meaning. A writer blocked on a lock
  waits in line; one that polls the lock with backoff can lose it to
  newcomers every time, which is starvation again. Asked.

**Decided.** By Irakli: one queue per branch for every local writer;
direction F, an owner process that schedules sync around local writes and
holds the lock only for the root swap. G stays a column to measure.

## 2026-11-25, Directing: writer branches measured

**Asked.** Does G, a branch per writer and a reconciler, reach zero
without waiting?

**Learned.** It reaches zero, nothing went missing from main, and its
writers were a little faster than the queue's under load (p95 188 against
259 ms at 16). The long eval landed every time, slower than under the
queue (522-726 against 270-300 ms). The price is elsewhere: a write is on
main a reconcile pass later, and a pass over 16 branches took 282 ms;
concurrent writes to a one-valued field are both kept with no conflict
reported, so an agent cannot tell its write was contested; merges run no
rules; the shared checkout index collides across branches. The writers'
p50 is no better than the queue's: each eval still pays the cold start,
and its pull of main.

**Decided.** Not decided. G meets the objective and moves the cost from
waiting to visibility and conflict reporting.

## 2026-11-25, Directing: backoff, and two tradeoffs

**Asked.** What backoff means in a queue. Irakli: a pause after a queued
write loses to a writer outside the queue, and spacing sync while local
writers are busy; not polling the lock. Irakli: the queue and writer
branches are different tradeoffs. Did G set upstreams and push? How does
Dolt do this; what other prior art is there?

**Learned.** G used one-shot pulls both ways, no upstreams, no pushes; a
one-shot pull keeps a sync base, so each merge was incremental.

**Decided.** Backoff as above.

## 2026-11-25, Directing: prior art

**Learned.** [prior-art.md](prior-art.md). Dolt matches direction F
closely: a server the CLI finds through a file, a commit lock per branch,
merges computed outside the lock; but it fails a commit after 5 retries.
Dolt and jj both keep writer branches or heads apart and report conflicts
as data, which the G prototype does not. A third remedy for starvation
exists that was not measured: priority by age kept across retries
(Clojure, Greedy).

**Decided.** Not decided.

## 2026-11-25, Directing: writer branches lose updates

**Asked.** Irakli: writer branches that pull main and reconcile locally,
with the reconciler taking them from a queue, make a hybrid like peers
syncing; pulls should run rules.

**Learned.** Built and measured on the guide's counter. No failures, but
4 concurrent increments end at count 1, and running rules after every
pull does not help: an `increment` is a command, commands are not stored,
so by the time branches merge there is nothing left to run the rule on.
The queue counted every increment. This is not specific to local
branches: two peers incrementing apart and then syncing should lose them
the same way (open hypothesis), so the remote problem, set aside, holds
the same trap.

Age priority (H) reached zero and was slower than the queue everywhere.

**Decided.** Not decided by the maintainer. On the evidence, writer
branches are ruled out for read-modify-write rules unless what they read
is derived from stored, commutative facts.

## 2026-11-25, Directing: the counter is modeled wrong

**Asked.** Does the lost-update result settle writer branches?

**Learned.** Irakli: peers lose increments the same way, because the
counter is modeled wrong; asserting a count lets one count win; a counter
type that keeps every increment, like a set, and counts them preserves
all, which is not what the guide's example models. So the measurement
indicts the model, not the merge. Two things stand beside that: the
counter is the guide's own example, so agents write it that way; and some
invariants cannot be made commutative (the next bug ident, claiming a
task). The queue keeps both locally; writer branches and peers keep
neither.

**Decided.** Not decided. A modeling guideline (keep events, derive
counts) and fixing the guide's example are separate from this topic.

## 2026-11-25, Directing: the approach

**Asked.** Keep writer branches for commutative data and peers, the queue
for local writes?

**Learned.** Irakli: the queue now is right; a daemon like sapling's,
which stays up for a while, is the way to go, because it keeps caches
warm; reads are not serialized; the daemon syncs in the background when
writers are idle and interleaves when they are not.

**Decided.** The approach, in the topic's Approach section. Phase moves
to Designing; the implementation decisions it opens are on the agenda.
Building starts in a later session, after this is read cold.

## 2026-11-25, Designing: no daemon running

**Asked.** What does a command do when no daemon is running? The agent
suggested taking the queue lock in the CLI.

**Learned.** Irakli: it brings the daemon up. Left open: what it does
when the daemon cannot be started (a sandbox that kills a command's
children), where taking the lock in-process or failing are the choices.

**Decided.** A command that finds no daemon starts one.

## 2026-11-25, Designing: when the daemon cannot start

**Asked.** What does a command do when it cannot bring the daemon up?
Irakli: then the shared queue cannot work, a fallback is needed, and he
does not know what it is.

**Learned.** That conflicts with the measurements: the queue that reached
zero was a lock file taken by each CLI process, with no daemon. A queue
per branch can be a lock file both the daemon and an in-process command
take, so a command that cannot start the daemon takes the branch's lock
itself and stays ordered with everything else. It loses warm caches and
background sync, not correctness. Sync then has to run in the command, as
today, or wait for a daemon.

**Decided.** Not decided. Proposed: the per-branch queue is a lock file
shared by the daemon and the CLI; the daemon is how commands get warm
caches and background sync, not how they get ordered.

## 2026-11-25, Designing: how processes share the queue

**Asked.** Irakli: how do multiple processes share the queue, or manage
ordering?

**Learned.** The prototype's queue is an exclusive `flock` on a lock file
per space: the kernel lets one process hold it, blocks the others until
it is released, and releases it when the holder exits, so a crash cannot
leave it held. It orders writers one at a time; it does not promise who
goes next. What we measured showed no writer left behind (the longest
wait at 16 writers was ~316 ms, and the long eval waited ~50-80 ms for
its turn), but that is not a guarantee.

**Decided.** Not decided: whether one-at-a-time is enough, or the queue
must also be first-come-first-served.

## 2026-11-25, Designing: the lock is the fallback

**Asked.** Is one writer at a time enough, or must writers be served in
arrival order?

**Learned.** Irakli: the `flock` approach is good enough; build the daemon
anyway, with the lock as its fallback.

**Decided.** The queue per branch is an `flock` the daemon and the CLI
both take; the daemon is built on it for warm caches and background sync.
This sitting ends here: the next starts with the implementation decisions
on the agenda, after this is read cold.

## 2026-11-26, Designing: the checkout index, read cold

**Asked.** The sitting opened with the four questions, answered from the
files: we know the approach and that an `flock` queue alone met the
objective; we are designing; we need the implementation decisions on the
agenda; we are going to one matrix each, then the queue's build. Before
the first matrix, reading `account_authority.rs` cold turned up the
question this entry ends on.

**Learned.** Two things the ledger had wrong or missing:

- The retain warning that H5 rests on does not follow only a head
  publish. The `Resolve` provider also calls `remember_head`
  (`account_authority.rs:323-340`), so every command that reads a branch
  head writes the checkout index. A failed eval that printed the warning
  may only have read the head; H5's "publishes a head before its own
  commit" is now a reading to re-test, not the only one.
- The checkout index is one space per repository (`tonk/revisions`), not
  per branch. A queue per branch does not order its writers, and reads,
  decided as not queued, are among them. Those two decisions and the
  index cannot all stand as they are.

Sapling's repository (`dialog-db/sapling`) could not be attached to this
session, so the lifecycle matrix cannot yet cite its modules from source;
the ledger's row on them stays a hypothesis.

**Decided.** Not decided. Open, asked of Irakli: what is remembering a
head on read for? The answer decides whether reads stop writing the index
or the index gets an order of its own.

## 2026-11-30, Building: the checkout index, measured, and the go-ahead

**Asked.** The question left open (what is remembering a head on read
for?) was not answered directly. Irakli, relayed by the session that
started this one: pass whatever needs to be passed and work on the fix for
concurrency. The relay pointed at the comment above the `Resolve`
provider: remembering on read is deliberate, so every head the replica
observes stays a checkout target. It proposed checking whether entries go
missing before deciding the index needs a lock.

**Learned.** Measured on `main`: no committed revision was missing from
the index in 12 runs at 2-16 writers. All 15 warnings were the file store
refusing a second writer of the same content-addressed entry. H5 is
refuted: the warning came from reads as often as from publishes, and
nothing was lost.

**Decided.** The index gets no lock of its own; a writer that finds an
entry's lock held waits briefly and tries again. Reads keep writing it
unqueued, so "reads are not queued" and "a queue per branch" both stand.
Building starts with the per-branch queue, in a pull request of its own
from `origin/main`; this topic's phase is Building for the queue,
Designing for the daemon.

## 2026-11-30, Building: the queue landed, and the account repository

**Asked.** Irakli, relayed: open the queue's pull request now, and queue
the account-level writes too, in a pull request of their own.

**Learned.** The queue as built (#1382, merged) met the bars: 0 of 90
evals failed at 2-16 writers, against 67 of 90 on `main`, none lost; the
500-note eval landed first time in 3 of 3 runs
([research journal](../../research/concurrent-cli-writes/journal.md),
"the queue, built"). The account repository is not in any site: it lives
in the profile, so a site's lock does not reach it, and every command with
a linked account mounts it, which writes its branch (migration, upstream,
the replica stamp). Its lock is keyed by the repository's DID and the
branch, under the profile's state directory. Within one process a turn is
shared by every task that takes it, so the account test stands in for a
second process with a second open file description on the lock file.

**Decided.** The account repository's writers take a turn per branch
(#1386): mounting, the account sync through its pull or hydration and the
authority it retains, a device's revocation and custody rotation. Pushes
stay unqueued, as on a space. Writes to a second branch while the first is
held (the account-access branch during the sync, onboarding custody's
`main`) stay unqueued until a lock order is decided; that is an open
question for the queue, not for the daemon.

## 2026-11-30, Building: does the account queue fix a collision today

**Asked.** Irakli: is there a test that shows #1386 fixes a concurrent
writer problem? There was not; `account_queue` shows the lock is taken and
that mounting waits, not that two processes collide without it.

**Learned.** The `tonk` binary has no account commands. A CLI process
writes the account repository only through `tonk space new` with a linked
account, which mounts the account and retains the new space's delegation
into it (`site.rs:746`), 6 commits per space; browser space-linking also
reaches it (`space_link.rs:1268`). N real `tonk space new` processes against
one hydrated account fixture, 3 rounds at N = 2, 4, 8: 0 failures, 0
warnings and every expected commit on the account branch, on `main`
(`f1762a0`) and on #1386 alike
([harness and runs](https://github.com/tonk-labs/tonk/tree/ed61b84/research/concurrent-cli-writes),
`harness/account-processes.patch`, `runs/2026-11-30-account-space-new.txt`).
`main` holds because `space::create` takes `creation_guard`, a blocking
`flock` on the store's creation lock, for the whole creation, account
writes included. Account sync, revocation and custody rotation have no CLI
command; their callers are library and worker paths.

**Decided.** Irakli: keep #1386 and land it once green. It orders nothing
the CLI reaches today; it orders the account repository's writes once the
CLI changes, which the daemon (BUG-371) will do, for example by running the
account sync in the background beside commands that create spaces. The
regression test for it comes with that change.
## 2026-11-30, Designing: the daemon's implementation decisions

**Asked.** Irakli, relayed: go ahead with the daemon (BUG-371); decide what
the evidence settles, bring him only what needs him.

**Learned.** Sapling's repository cannot be attached to this session, so its
modules cannot be cited. tonk-agent-peer's owner has the lock, socket and
build-stamp handover the daemon needs, but serves an MCP peer directory and
neither starts a process nor exits when idle. In this harness a process
detached with `setsid` outlives the tool call that started it.

**Decided.** One matrix each:
[lifecycle](design-daemon-lifecycle.md) (a small module in tonk-cli on the
owner's pattern), [discovery](design-daemon-discovery.md) (a Unix socket in
the space's directory, named by build and environment),
[idle](design-daemon-idle.md) (a fixed period, overridable; the period is
asked of Irakli, 300 s until then) and
[harness](design-daemon-harness.md) (never required: in-process with the
lock when it cannot start or answer). Scope for the first build: the daemon
serves `tonk eval` when auto-sync is off for that command (`--no-sync`,
`TONK_NO_SYNC`), the way the measured agent swarms ran. With auto-sync on,
a command runs in-process as before: sync's network round trips and their
warnings belong to background sync (BUG-372), which will move them into the
daemon. Inside the daemon, writes to one branch take turns on an async
mutex per branch: the per-branch `flock` is shared by every task in one
process, so it orders the daemon against other processes but not its own
requests against each other.

## 2026-12-01, Building: the daemon

**Learned.** Built on the matrices. It keeps every bar (0 of 90 failed at
2-16 writers, the long eval lands first time) and saves ~9 ms a served
command; `tonk help` takes 15 ms, so the CLI's start is now most of a warm
command (research journal, "the daemon, built"). Without the daemon's
per-branch mutex, a long inline eval through the daemon failed 3 of 3: its
requests share the process's `flock` turn, so only the mutex orders them.

**Decided.** The daemon serves inline `tonk eval` with auto-sync off; the
rest stays in-process. Next for the daemon: background sync (BUG-372), and
what makes the CLI's own start take 15 ms.

## 2026-12-01, Building: the idle period

**Asked.** Should an idle daemon exit 5 minutes after the last command,
overridable with `TONK_DAEMON_IDLE_SECS`? Irakli: "yes, 5 minutes is fine
and env variable sounds like a good choice."

**Decided.** 300 s, overridable with `TONK_DAEMON_IDLE_SECS`, as built.

## 2026-12-01, Redirected: everything through the daemon

**Asked.** Irakli, relayed, on #1388 as first built: "Why not activate use
daemon? I already asked you for porting what sapling does, instead you do
daemon that is under utilized and provides no meaningful improvement." The
relayed brief: port sapling's lifecycle; make the daemon the default path
for every command that opens a space, reads and writes, inline, files and
stdin, with or without sync; move sync into it (BUG-372); find where the
~15 ms between `tonk --version` (~4 ms) and a warm commit in the daemon
(~8 ms) goes, and reach a warm write p50 of 15 ms or less against ~35 ms
cold, on the release build as well as dev. Then: "You don't have to port
all of the sapling, but general architecture is what I was hinting at.
Everything talking to daemon not some thing here somethings there and what
not." Relayed with it: the daemon is the only process that opens storage,
writes and syncs; in-process is the fallback and runs the same code; any
command that cannot go through the daemon is listed with the reason.

**Learned.** The first build answered a narrower question than was asked:
the brief's "keep the space open between commands" was read as "serve the
commands where that is easy". Profiling the first build's warm path
(strace, dev): before the client wrote to the socket it had opened the
profile and built an HTTP client (reading the CA bundle twice) for
telemetry, even with `DO_NOT_TRACK=1`, and read the registry; the daemon
then did the same telemetry work again per request.

**Decided.** [Lifecycle](design-daemon-lifecycle.md): sapling's, ported.
[Wire](design-daemon-discovery.md): the client passes its arguments,
working directory, environment and its three standard descriptors; the
daemon runs the same `run(argv)` the fallback runs. [Scope](design-daemon-scope.md):
every command but `help`, `daemon`, `telemetry` and `update`.
[Threads](design-daemon-threads.md): a thread per command on one runtime,
after a background pull deadlocked the single-threaded daemon on the
account-session lock. [Sync](design-daemon-sync.md): pulls fetch and
rebase with no turn held and take the turn only to swap the head; whether
a write waits for its push is asked of Irakli.

## 2026-12-01, Decided: push, fallback, browser and spawned output

**Asked.** Whether a write waits for its push (asked of Irakli with the
two options in [sync](design-daemon-sync.md)), and the commands that do
not go through the daemon, with two differences in how it runs commands.

**Decided.** Irakli, relayed: (A) stays, a write does not wait for its
push; `tonk push` is the command that waits, and through the daemon it
flushes everything queued and reports the real outcome. In the fallback a
write pushes before it exits, as before. Fix both differences: the client
opens browsers, in its own environment; a spawned task's output reaches
the client while the command runs, and the daemon's log after. Built, and
recorded in [sync](design-daemon-sync.md) and [scope](design-daemon-scope.md).

**Learned.** Releasing a finished command's descriptors on the client's
streams must touch only the ones the command still owns: the writer
thread's copies close when it ends, and pointing a number freed that way at
`/dev/null` hit whatever reused it, another client's socket. Seen as a
command answered with its exit code whose client saw the connection close
(`connection_commands.rs`, 3 of 5 runs), fixed and 6 of 6 since.
