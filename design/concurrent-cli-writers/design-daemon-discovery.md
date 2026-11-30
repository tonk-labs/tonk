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
