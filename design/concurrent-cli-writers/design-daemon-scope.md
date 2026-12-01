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

Known differences when the daemon runs a command: a browser opened by
`space link` or `join` opens from the daemon's environment (the one it was
started with), and a command's own `tokio::spawn`ed tasks see the daemon's
streams (`/dev/null`), not the client's.

Decided 2026-12-01 (agent, on Irakli's requirement).
