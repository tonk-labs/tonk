# Design: how the daemon runs commands side by side

Decision: whether the daemon's commands are tasks on one thread or each
gets a thread. For: every command going through one process.

| criterion \ approach | A. Tasks on one thread (`LocalSet`), as first built | B. A thread per command, driven by one multi-threaded runtime (`Handle::block_on`) |
|---|---|---|
| a command blocks on a file lock another command holds | 🔴 the whole daemon stops: seen with the account-session lock, a background pull holding it shared while a command's site open waited for it exclusively, and the registry and space-creation locks would do the same | 🟢 only that command waits |
| shared warm state | 🟢 `Rc` | 🟢 `TonkSite` is `Send + Sync`; open sites in a `Mutex` map, by directory |
| a command's future need not be `Send` | 🟢 | 🟢 `block_on` polls it on its own thread |
| the queue's re-entrancy | by task | by task, or by thread outside one |
| cost | none | a thread per connection |

Decided 2026-12-01 (agent): B. Locks taken on async paths also became
waits a daemon can afford: the account-session lock waits on a lock in
memory first (readers preferred, so a remote call inside a remote call
never queues behind a writer), then takes the file lock off the thread; the
branch queue orders a process's tasks with an async mutex before its
`flock`. A command whose client hangs up is cancelled: its copies of the
client's descriptors are pointed at `/dev/null` at once, its file-lock
waits give up, and its future is dropped at its next await.
