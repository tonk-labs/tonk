# Design: sync in the daemon

Decision: how auto-sync runs once every command goes through the daemon
(BUG-372, folded into #1388). For: Irakli, relayed 2026-12-01: "background
sync when writers are idle, interleaved when they aren't, fetch and rebase
outside the per-branch lock, the lock held only to swap the root."

The pull is settled by dialog's own split: `Pull::prepare` fetches the
upstream, rebases local changes onto it and persists the merged tree with
no lock held, and `PreparedPull::commit` publishes the head only if it is
still the one the merge was made on. `sync::pull` now does the first with
no turn, takes the branch's turn for the second, and prepares again when a
writer moved the head in between. This holds in-process too.

What is open is a write's push:

| criterion \ approach | A. Background push: the command returns once its commit is local; the daemon pushes when writers fall quiet (25 ms), or within 1 s while they don't | B. The command waits for its own push, run by the daemon's sync loop |
|---|---|---|
| a write's latency | 🟢 a local commit | 🔴 a local commit and a push round trip |
| several writes | 🟢 one push carries them | 🟡 one push each, interleaved |
| the command that wrote learns whether its push landed | 🔴 no: the receipt says `push: queued`; a failure is told to the next command against that space, on stderr, and `tonk status` shows the space ahead | 🟢 yes, as today: `pushed` or `failed`, with the recovery warning on stderr |
| pull before a write or read | 🟢 in the background, when the last is older than 5 s | 🟢 same |
| contract change | 🔴 `tests/cli/sync.rs` `eval_flushes_its_local_receipt_before_a_timed_out_push_finishes` pins B's stderr | 🟢 none |
| before the daemon exits | 🟢 queued pushes are flushed | n/a |

Built: A, behind the question. The background work runs on the daemon's
sync thread under the environment of the command that left it (its remote
deadline, its opt-outs).

Decided 2026-12-01 (Irakli, relayed): A. "A write does not wait for its
push. A command that wants to block on the remote has one: `tonk push`
… waits until the push lands, or fails, and reports which." And: in the
fallback (no daemon, or `TONK_DAEMON=0`) nothing can queue, so a write
pushes before it exits, with the receipt and stderr as before the daemon.

Built that way: `tonk push` in the daemon waits for a background job on
the space to end, takes over the push it had queued, pushes, and reports
the outcome (queueing it again if it failed). Both contracts are pinned in
`tests/cli/sync.rs`: `eval_queues_its_push_and_a_later_command_reports_it_failed`
and `eval_without_the_daemon_waits_for_its_push_after_flushing_its_receipt`.
