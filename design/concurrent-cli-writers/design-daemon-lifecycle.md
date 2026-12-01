# Design: where the daemon's lifecycle comes from

Decision: what the CLI's daemon is built from: starting it, one instance
per space, handing over to a newer build, and exiting when idle. For: the
topic's [approach](../concurrent-cli-writers.md), a daemon a command
starts, which keeps the space open so caches stay warm, and orders writes
through the per-branch lock that the CLI also takes.

| criterion \ approach | A. Copy sapling's daemon modules (`auto_start.rs`, `instance_lock.rs`, `runtime_dir.rs`, leases) | B. Extend tonk-agent-peer's owner (`rust/tonk-agent-peer/src/owner.rs`) | C. A small daemon module in tonk-cli, on the owner's pattern |
|---|---|---|---|
| what it serves | ? sapling's kernel commands; whether its lifecycle modules separate from its kernel is an open hypothesis ([claims](claims.md)) | MCP tool calls against a `tonk_worker::LocalPeer`, one peer directory (`~/.tonk/agent-peer`), not a CLI space | `tonk eval` against the `TonkSite` the CLI already opens, one daemon per space |
| one instance per space | ? `instance_lock.rs` (not read) | 🟢 an `flock` on `peer.lock`; whoever holds it owns the peer, the rest forward over `peer.sock` | the owner's pattern: an `flock` on `<site>/daemon/daemon.lock`, a socket beside it |
| started by a command | ? `auto_start.rs` (described in the topic as a double fork and a new session; not read) | 🟡 no: the MCP host starts every process, and the first to call becomes the owner | a command that finds no daemon spawns `tonk daemon` in a new process group and waits up to 2 s for its socket |
| exits when idle | ? leases (not read) | 🟡 no: it lives as long as its host session | the daemon exits after an idle period with no request in flight, and when its space's directory is gone |
| a newer build takes over | ? | 🟢 the client sends its binary's build stamp; an older owner yields | the same build stamp; an older daemon answers "stale" and exits, and the client starts the new one |
| can be read and checked here | 🔴 `dialog-db/sapling` could not be attached to this session; nothing can be cited from source | 🟢 in this repository | 🟢 in this repository |
| cost | 🟡 copy a binary crate's modules and adapt them to a `TonkSite` | 🟡 untangle the owner from `LocalPeer`, the MCP wire format and the loopback worker API | a module of a few hundred lines; the owner's socket, lock and build-stamp handover rewritten for CLI requests |

Decided 2026-11-30 (agent, on the evidence above): C. A cannot be cited or
checked from this session; B serves a different thing (an MCP peer
directory, not a CLI space) and starts no process of its own; C takes B's
proven pattern (lock, socket, build stamp) and adds what B lacks (auto-start,
idle exit). If sapling becomes readable, A is the comparison to make before
the daemon grows leases or more commands.

## Superseded 2026-12-01

Irakli, relayed, on #1388 as first built: "Why not activate use daemon? I
already asked you for porting what sapling does, instead you do daemon that
is under utilized and provides no meaningful improvement." Then: "You don't
have to port all of the sapling, but general architecture is what I was
hinting at. Everything talking to daemon not some thing here somethings
there and what not." Sapling's source is now readable (reference copy on
`research/concurrent-cli-writes-artifacts`, `sapling-reference/`, from
`dialog-db/sapling` `af3c2fc`), so A can be cited.

| criterion \ approach | A. Sapling's lifecycle, ported | C. The module as first built |
|---|---|---|
| one instance | 🟢 an `flock` instance lock in a private runtime directory (`$TONK_RUNTIME_DIR`, else `$XDG_RUNTIME_DIR/tonk`, else `$TMPDIR/tonk-<uid>`), mode 0700, owner checked; the lock alone says a daemon runs (`instance_lock.rs`) | an `flock` in the space's directory, one daemon per space |
| one daemon per profile | 🟢 a second lock on the profile's directory itself, so two runtime directories never serve one profile (`data_lock.rs`); taken once the directory exists, so a refused command creates nothing | 🔴 none |
| started by a command | 🟢 only a failed connect starts one: `/proc/self/exe` re-executed as `tonk daemon run`, `setsid` and a second fork, inherited descriptors close-on-exec, stdio `/dev/null`, cwd `/` (`auto_start.rs`); readiness is the next connect succeeding, backing off 2-250 ms for up to 10 s | `current_exe`, one `setsid`, a 2 s wait |
| exits when idle | 🟢 no command or lease for the idle period (300 s, `TONK_DAEMON_IDLE_SECS`); a lease is a held connection (`lease.rs`); a status probe does not count | no request for the idle period |
| stops cleanly | 🟢 socket removed first, queued connections answered "leaving", in-flight commands finish (5 s grace after a signal), queued pushes flushed, locks released last (`daemon.rs` stop) | socket removed, in-flight drained |
| a newer build | 🟢 the client sends its build stamp; a daemon of another build answers "leaving", finishes what it runs and exits, and the client starts its own (sapling instead warns and keeps serving: a tonk build may change how data is read) | the same, under a per-build socket |
| also leaves when | 🟢 its lock file or the profile's directory is replaced or removed (sapling handles neither; its PDDs name the wiped-runtime-directory case) | the space's directory is gone |

Not ported: sapling's HTTP routes (see [discovery](design-daemon-discovery.md)),
its workers, kernel and grants, the pidfd check of a lock's holder
(`tonk daemon stop` signals the pid in the lock file once the lock is seen
held), and the daemon's log files.

Decided 2026-12-01 (Irakli, relayed): A, the architecture rather than the
code.
