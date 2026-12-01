# Design: whether an agent's harness lets the daemon outlive its command

Decision: whether the daemon can be relied on, or must be optional. For:
the decided fallback, a command that cannot start the daemon runs
in-process with the per-branch lock.

| harness | evidence | daemon outlives the command |
|---|---|---|
| Claude Code, cloud session (this one) | a process detached with `setsid` and a double fork from a Bash tool call was alive on the next call, re-parented to PID 1 (2026-11-30) | 🟢 yes |
| Claude Code, local; Codex; Cursor; CI steps | ? not tested here | ? |

Decided 2026-11-30 (agent): the daemon is never required. A command that
cannot reach or start one within 2 s, or whose daemon does not answer,
runs in-process with the per-branch lock as before; `TONK_DAEMON=0` turns
the daemon off. A request the daemon received but did not answer is
reported, not run again, since it may have committed.

Updated 2026-12-01: with sapling's lifecycle, a client tries for up to
10 s (longer than a daemon's longest stop, so one arriving as a daemon
leaves reaches the next), but runs in-process at once when no daemon can
be started (three starts that never took the instance lock, a spawn that
failed, an unsafe runtime directory, a socket path too long) or another
daemon holds the profile from another runtime directory. A command the
daemon received but did not answer is still reported, not run again.
