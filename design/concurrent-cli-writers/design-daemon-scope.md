# Design: which commands go through the daemon

Decision: which commands the daemon runs. For: Irakli's "Everything talking
to daemon not some thing here somethings there", relayed 2026-12-01: every
command that touches a space or the profile is a request to the daemon, and
in-process is only the fallback, running the same code.

| command | through the daemon | why |
|---|---|---|
| `eval`, `show`, `query`, `assert`, `retract`, `log`, `status`, `restore`, `branch`, `switch`, `export`, `import`, `render`, `push`, `pull`, `remote`, `blob`, `concept`, `view`, `element`, `invite` | 🟢 yes | they open a space |
| `space` (all), `join`, `identity`, `migrate` | 🟢 yes | they touch the profile or its registry; those that change the profile or its account (`identity --reset`, `join`, `migrate`, `space link`, `space transplant`, `space rm`) retire the daemon after they run, so nothing keeps serving from what it opened before |
| `help`, no command, `--version`, a parse error | no | touch neither; a parse error is reported before anything is sent |
| `daemon` | no | the daemon's own commands |
| `telemetry` | no | reads and writes only the telemetry setting |
| `update` | no | replaces the binary the daemon runs; the next command, of the new build, finds the old daemon "leaving" and starts its own |

Every command still runs in-process when no daemon can start or answer, or
with `TONK_DAEMON=0`: `main` calls the same `run(argv)` the daemon calls.

No difference left when the daemon runs a command (Irakli, relayed
2026-12-01: fix both):

- A browser a command opens (`space link`, `join`, account linking) opens
  from the client's process, in its environment: the daemon asks the client
  over the connection (`open <url>`) and waits for its answer.
- A task a command spawns (`invocation::spawn`) keeps the command's
  streams, so what it prints reaches the client while the command runs.
  Whatever runs on after the command has answered writes to the daemon's
  log (`<runtime dir>/<key>.log`, shown by `tonk daemon log`), as does
  anything the daemon writes outside a command.

Decided 2026-12-01 (agent, on Irakli's requirement).
