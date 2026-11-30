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
