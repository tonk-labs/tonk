# Design: when the daemon exits

Decision: how long a daemon with nothing to do stays up. For: warm caches
across an agent's commands, without a process left behind for good.

| criterion \ approach | A. Exit at once after each command | B. A fixed idle period, overridable by `TONK_DAEMON_IDLE_SECS` | C. Never exit until the machine restarts |
|---|---|---|---|
| warm caches between an agent's commands | 🔴 none: every command starts it again, slower than in-process | caches survive gaps shorter than the period | 🟢 always |
| a process left behind | 🟢 none | one per space and build, for the period after the last command | 🔴 one per space ever used |
| a space deleted while it runs | n/a | 🟢 it also exits when its space's directory is gone | 🟡 only with that check |

Decided 2026-11-30 (agent): B. Period decided 2026-12-01 (Irakli): "yes,
5 minutes is fine and env variable sounds like a good choice": 300 s,
overridable with `TONK_DAEMON_IDLE_SECS`.
