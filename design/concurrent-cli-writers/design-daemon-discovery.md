# Design: how a command finds the daemon and talks to it

Decision: where a command looks for its space's daemon, how it reaches it,
what it sends, and what keeps another user or a stale daemon out. For: the
same approach; a command must reach a daemon that holds *its* space with
*its* configuration, or run in-process as before.

| criterion \ approach | A. Dolt's info file: `pid:port:secret` beside the data, loopback TCP with the secret ([prior art](prior-art.md)) | B. A Unix socket at a fixed path in the space's directory (tonk-agent-peer's `peer.sock`) | C. B, with the socket name keyed by what changes the daemon's behaviour |
|---|---|---|---|
| finding it | read the file, check the pid, connect | connect to `<site>/daemon/daemon.sock` | connect to `<site>/daemon/<key>.sock`, where `<key>` hashes the binary's build stamp and the environment the site is opened with (`HOME`, `TONK_SPACES_STATE`, `TONK_UNSAFE_ALLOW_DEVICE_ROOT`) |
| who may connect | the secret, mode 0600 | 🟢 the socket's directory permissions; no network listener | 🟢 as B |
| a daemon opened with another configuration | 🟡 one daemon per data directory: a client with another environment is served with the daemon's | 🟡 as A | 🟢 a different environment or build reaches a different socket, so a client is never served with another's configuration |
| stale state after a crash | pid check | the instance lock is released by the kernel; a socket that refuses a connection is replaced by the next daemon | as B |
| path length | none | 🟡 a Unix socket path is limited to ~100 bytes | 🟡 as B: a site path that does not fit runs in-process |
| cost | a TCP server and a secret | 🟢 the owner's code | 🟢 B and a hash |

Decided 2026-11-30 (agent): C. The request is one JSON line: the sources
(inline text, or a file by absolute path), the output options, and whether
auto-sync is on; the answer is one JSON line with stdout, stderr and the exit
code. A command whose sources the daemon cannot read the same way (stdin,
the bundled library), or that is bound to a connection, runs in-process.

## Superseded 2026-12-01

With every command going through the daemon (Irakli: "Everything talking
to daemon"), what crosses the socket is no longer one eval but any command.

| criterion \ approach | A. Sapling's wire: typed HTTP routes on the socket, the client renders the answer | B. The client sends its arguments, working directory and environment and passes its stdin, stdout and stderr (`SCM_RIGHTS`); the daemon runs the same command code against them and answers the exit code | C. As B, but output captured into the answer instead of passing descriptors |
|---|---|---|---|
| one code path for daemon and fallback | 🔴 a route and a client renderer per command, beside the in-process command | 🟢 the daemon and the fallback both run `run(argv)` | 🟢 as B |
| commands covered | 🔴 each one ported by hand (some 25 commands) | 🟢 all | 🟢 all |
| output order, streaming, terminals | 🟢 streamed bodies | 🟢 the command writes the client's own descriptors, through a writer thread per command so a slow reader holds up only its command; `is_terminal` answers for the client's | 🔴 nothing until the command ends; no terminal |
| prompts (`tonk space rm`) | 🔴 a route of its own | 🟢 the client's stdin | 🔴 no stdin |
| what it costs | the routes | 🟡 everything a command reads from "the process" goes through `invocation`: print macros, stdio, `var`, `current_dir`, relative paths; `process::exit` ends only the command | 🟡 as B, less stdin |
| socket path | sapling: one runtime directory per user | 🟢 the private runtime directory; the socket named by a hash of what selects the profile (`HOME`, `XDG_DATA_HOME`, `TONK_SPACES_STATE`, `TONK_UNSAFE_ALLOW_DEVICE_ROOT`) | as B |

Decided 2026-12-01 (agent): B. The first build's socket under the space's
directory also ran into the length limit in practice: a scratch directory's
site path made it fall back to in-process silently.
