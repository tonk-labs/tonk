# CLI and Daemon Foundation

The Sapling daemon is the one process on a device that every window, every
command, and every agent talks to. Before the daemon can hold a database, it
must exist as a process. It must start, answer requests, write diagnostics, and
stop cleanly. This design covers that foundation.

The design has one binary, `sapling`. The binary runs the daemon, and it is also
the command-line client for the daemon. The process model copies the Chrome web
browser. Many clients share one daemon. The first client that needs a daemon
starts one. The daemon exits when no client needs it. No database is present in
this design. It fixes the process, the wire, and the client.

## Goals

- One binary runs the daemon and also acts as the command-line client.
- A client that needs a daemon and finds none starts one.
- One daemon at most serves a runtime directory or a data directory at a time,
  and concurrent starts never produce two.
- A daemon that a client started exits after all clients release it.
- A client holds a daemon alive with a lease that the kernel releases when the
  client dies.
- The daemon speaks HTTP over a Unix domain socket with the route grammar of
  Tonk.
- Request and response bodies stream, and binary bodies travel as raw bytes.
- A trivial surface of `status`, a check, and a lease proves the path from
  client to daemon.
- The daemon stops cleanly on a signal and leaves no socket behind.
- The daemon and the client write structured, leveled diagnostics through the
  `tracing` ecosystem.
- The client output serves a person by default and an agent with `--json`, with
  one error shape and fixed exit codes.
- Parallel tests run isolated daemons that never touch the daemon of the person.
- The structure does not prevent macOS or Windows, but only Linux is built and
  tested.

## Non-goals

- Dialog DB. Storage, queries, writes, evaluation, and sync are out of scope.
  This design holds no repository. ([Sapling])
- The data vocabulary. The Tonk routes under `/api/repository/...` are out of
  scope.
- Authority. Capabilities, peer credentials, and scoped access are out of scope.
  File permissions on the runtime directory are the only access boundary here.
  ([Sapling])
- Windows. The native window that renders a view is out of scope.
- A REPL. The CLI runs one command for each process. An interactive session, and
  a notation input language for it, are out of scope.
- Keep-alive policy. A session component that keeps a daemon running with no
  window open is out of scope. This design builds only the mechanism.
- Restart and in-place upgrade. Here, a person stops the old daemon, and the
  next client starts a new one.
- `Range` requests, resumable uploads, and a binary encoding for structured
  values (dag-cbor).
- Log output to journald.
- A list of all daemons on a device.
- The `sapling:` URI and how it maps onto routes.
- The layout of the data directory, and what is stored in it. This design keeps
  only the data lock there.

## The Binary and Its Roles

PDD000 names a CLI that is "an interface to the daemon and to each space, for
people and for agents". This design makes that CLI and the daemon one binary.
The first subcommand selects the role.

`sapling daemon start` runs the daemon. Every other command of the command index
is a client. The binary can have other roles too, which are not commands for a
person and do not show in the index. A client connects to the daemon, sends one
request, prints the result, and exits. The CLI has no REPL. It is interactive in
one sense only. A person or an agent types a command and reads the state of the
Sapling environment as text, not in a window.

The command tree of this design:

```text
sapling                        print the command index
sapling -h                     print the same command index
sapling status                 describe the daemon that serves this runtime
sapling daemon start           run the daemon in the foreground
    --exit-when-idle           run as an auto-started daemon (see below)
    --idle-timer <duration>    how long to wait when idle (default 10s)
sapling daemon stop            stop the daemon that serves this runtime
sapling daemon check           check that a daemon answers, and start one if none runs

global flags:
    --json                     print the response body of the daemon
    --expect-daemon            fail if no daemon runs, instead of starting one
```

A duration is a number with a unit, such as `10s` or `250ms`. `--idle-timer`
without `--exit-when-idle` is a usage error.

Bare `sapling` prints the index and exits, as bare `tonk` does. It never starts
a daemon.

`sapling daemon start` runs the daemon in the foreground. The command does not
return until the daemon stops. In other tools, a `start` command often starts a
process in the background and returns. This command does not do that.

_As a developer, I want to run the daemon in one terminal and send it commands
from another, so that I can watch its logs while I use it._

> The developer runs `sapling daemon start`. The daemon writes its startup
> events to the terminal. In a second terminal, the developer runs
> `sapling status` and reads the process id, the uptime, and the socket path.
> The daemon logs the request in the first terminal.

### Two Modes

The flag `--exit-when-idle` selects the mode of the daemon. Nothing else, such
as a test for a terminal, affects the mode.

| Behavior                | Foreground (no flag)        | Exit-when-idle (flag)          |
| ----------------------- | --------------------------- | ------------------------------ |
| Who starts it           | A person, by hand           | A client, with auto-start      |
| Idle timer              | Off. Runs until a signal.   | On. Exits when idle.           |
| Log output              | Standard error              | Files in the runtime directory |
| Loses the instance lock | Prints an error, exits `75` | Exits `75` with no message     |
| Fails to start          | Prints an error, exits `78` | Logs the error, exits `78`     |

A person can also run `sapling daemon start --exit-when-idle` by hand. That
daemon behaves as an auto-started daemon.

A lost race for the instance lock is normal, so a daemon in exit-when-idle mode
exits from it in silence. A failed start with code `78`, such as for an unsafe
directory or a data directory that another daemon holds, is not normal. So a
daemon in exit-when-idle mode writes that error to its log file, if it can open
one. See [One Daemon at a Time](#one-daemon-at-a-time).

## The Process Model

Chrome has one privileged browser process and many renderer processes. When a
person opens a Progressive Web App, the app reuses the browser process if it
runs. If no browser process runs, the app starts one. When the last window
closes, the browser process exits.[^chrome] Sapling copies this model. The
daemon is the browser process. A command or an agent is a client. A window is a
process that the daemon starts, on a channel of its own, and it counts as a
lease.

```text
  window ══  channel  ═════════════►  daemon  (one per runtime directory)
  agent  ──┬─  lease + requests  ──►    │
  sapling status ── one request ────────┘
```

PDD000 says that the daemon "starts with the person's session and runs with no
windows open". Under this design, that is a policy, not a rule. A session
component can hold a lease for the whole session. This design builds the lease
mechanism and does not decide that policy.

### Auto-start

Auto-start is when a client starts a daemon because it found none. These
commands do auto-start: `sapling daemon check`, `sapling open`, and any client
that opens a lease. These commands never do auto-start:

- `sapling status`. A diagnostic does not change the state it reports. If no
  daemon runs, `status` says so and exits with code `69`.
- `sapling daemon stop`. A stop has nothing to do if no daemon runs.
- Bare `sapling` and `sapling -h`.

A client with `--expect-daemon` does not do auto-start. It exits with code `69`
if no daemon runs. Scripts and tests use this flag to require an existing
daemon. The flag has no effect on a command that never does auto-start.

To start a daemon, the client runs its own executable as
`sapling daemon start --exit-when-idle`. The new daemon is fully detached. It
has its own session and no terminal. Its standard streams are `/dev/null`, and
its working directory is `/`. It gets no other file descriptor of the client. It
gets the default action for `SIGCHLD`, also if the client ignores that signal.
The client does not wait for it, and it never becomes a zombie process of the
client.

The client uses its own executable. On Linux, the client runs `/proc/self/exe`,
so the new daemon is always the same build as the client. On other systems, the
client runs the path of its executable. If an upgrade replaced the file at that
path, the new daemon is a different build.

The client then connects in a loop:

```text
deadline = now + 10s
held_since = none
loop:
    try connect to the socket
    if connected: send the request, return
    if --expect-daemon: exit 69
    if the instance lock is free:
        if the data lock is held:
            if held_since is none: held_since = now
            if now - held_since >= 1s: exit 78
        else:
            held_since = none
            start `sapling daemon start --exit-when-idle`, detached
    else:
        held_since = none
    if now > deadline: exit 69 ("no daemon became available")
    wait with backoff
```

A held instance lock means that a daemon exists. That daemon can still be on its
way up, or on its way down. The client waits, and starts no new daemon. A free
lock means that no daemon exists, so the client starts one. The client tests the
lock with a shared, non-blocking attempt, and releases it at once. The first
wait is 10 milliseconds. Each wait doubles, up to 250 milliseconds.

The client also tests the data lock, in the same way, but only in the branch
that can start a daemon. A free instance lock with a held data lock is an
overlap: another daemon, in another runtime directory, holds the data directory
of this client. A daemon that the client starts then exits with code `78`, and
the overlap does not go away if the client waits. So the client starts no daemon
when the data lock stays held for one second while the instance lock stays free.
In that case, it exits with code `78`. One second is the time that a daemon
waits for the data lock when it starts. A missing data directory or a missing
data lock file counts as a free lock. See
[The Data Directory](#the-data-directory).

The deadline is 10 seconds because a daemon can take 6 seconds to stop. See
"Stopping". A client that comes during a stop waits for the lock, and then
starts a new daemon. A new daemon takes some milliseconds to start. So the
client has 4 seconds of margin.

After the client connects, it waits for the head of the answer for at most 10
seconds. The wait does not include the body, because a body can stream for a
long time. If no head arrives in that time, the client exits with code `69`. It
does not start a daemon. A daemon that accepts a connection is alive, and it
holds the instance lock. A new daemon exits with code `75` and does nothing
else. So only a failed connection starts a daemon.

If no daemon becomes available before the deadline, the message tells three
causes apart. If the lock stayed free, each daemon that the client started
failed to start. The message gives the number of starts, and tells the person to
run `sapling daemon start` to see the error. If the instance lock is held, the
message says so. If the data lock is held, the message says that the data
directory belongs to another daemon. The message gives the process id in a lock
file only if the client makes sure that this process holds the lock, as
`daemon stop` does. A daemon that has not yet written its process id, or that
exits, is not confirmed.

The message of code `78` for an overlap contains these facts:

- The runtime directory of the client.
- The data directory.
- The process id and the runtime directory of the other daemon. The message
  gives them only if the data lock file names them, and if the client makes sure
  that this process holds the lock.
- The advice to set `XDG_RUNTIME_DIR` or `SAPLING_RUNTIME_DIR` so that the
  client reaches the other daemon.

`sapling status` never starts a daemon, so it never runs the branch of the loop
that tests the data lock. If no daemon responds and the data lock is held,
`status` exits with code `69`. Its message then also says that the data
directory belongs to another daemon.

A start is idempotent (safe to repeat), because the instance lock lets only one
daemon win. The loop covers a client that tries to connect while an idle daemon
shuts down. When the connection fails, the client waits while the old daemon
holds the lock. When the old daemon exits, the lock is free, and the client
starts a new daemon.

The loop does not cover a connection that fails after the connect succeeds. The
client then exits with code `70`. It does not try again, because it cannot send
the request a second time. For example, a client that streams its standard input
has read that input into the body of the first request. So a daemon that stops
answers each client that connected. This includes a connection that waits in the
backlog, and a connection whose request the daemon did not read yet. See
"Stopping".

A daemon can answer before it reads the whole body of a request, and close the
connection, as when it refuses a request in the middle of an upload. The rest of
the body then fails to send, but the answer waits in the socket. The client
stops sending, reads that answer, and reports it as it reports any other answer.
If the connection closes with no answer, the client exits with code `70`.

_As a person who opens two Sapling apps at the same moment, I want both apps to
share one daemon, so that two processes never fight over my data._

> Both apps find no daemon, and both start one. One new daemon gets the instance
> lock. The other exits with code `75`. Both apps connect to the daemon that
> won.

### Leases

A lease is one long-lived request that keeps the daemon alive. The client opens
`GET /api/sapling/lease` and leaves it open. The daemon counts the open leases.
When the client closes the request, the lease ends. Each window that the daemon
shows counts as a lease too. A lease is not an in-flight request. The daemon
counts leases and in-flight requests separately.

The lease is a stream of server-sent events (SSE). Each event carries one JSON
object with a `kind` field, the shape that Tonk uses for a frame of its query
streams:

```text
data: {"kind":"leased"}

data: {"kind":"shutting-down"}
```

A Tonk query stream also has control events, which have a `control` field and no
`kind`. A lease is not a query, so each of its events, `shutting-down` included,
keeps the `kind` form.

The first event is `leased`. It tells the client that the daemon counted the
lease, so the daemon will not go idle while the lease is open. The daemon sends
`shutting-down` to every lease holder when it starts to stop. If a lease holder
sees its stream end, it knows the daemon is gone. It can start a new daemon and
open a new lease.

A lease belongs to a client process, not to a window. A process that shows many
windows holds one lease. Chrome works the same way. It keeps one channel for
each renderer process, not for each tab.[^chrome]

When a client process dies, the kernel closes its socket. The lease ends with
it. The client sends no heartbeat. The daemon must notice a closed lease within
one second. An HTTP server does not always see that a peer closed an idle
stream. If the server does not see it, the daemon writes an SSE comment line to
each lease at a short interval. A write to a closed socket fails, and the
failure ends the lease.

The kernel closes a socket when the last copy of it closes. From its fork to its
exec, a child process has a copy of each file descriptor of its parent, also one
with `O_CLOEXEC` (see [Stopping](#stopping)). A lease holder that dies while its
child is in that window leaves its lease open until the child execs or exits.
The one-second rule counts from that close, not from the death of the holder. A
lease was measured to outlive its holder by about 4.7 seconds in this way.

One open lease costs one file descriptor and one idle task in the daemon. The
limit that matters is the number of open file descriptors. At startup, the
daemon raises its soft limit for open files to the hard limit.[^chrome] If the
raise fails, the daemon logs a warning and continues. The daemon logs the limit
it ends with, and `status` reports it.

In this design, only tests hold leases.

### When the Daemon Is Idle

The daemon is idle when no lease is open and no request is in flight. A request
is in flight from the time the daemon accepts it until the HTTP library of the
daemon takes the last part of the response. A slow upload is in flight for as
long as it takes.

The count can end before the daemon sends the last byte. The library keeps the
parts of a response in a write buffer, and sends them as the client reads. It
takes a new part while the buffer has space. So the end of a response can still
be in the buffer when the count ends. A stop does not wait for the count. It
waits for the connections themselves, so the client gets the end of its answer.
See [Stopping](#stopping).

The daemon counts a new connection as in flight from the accept until its first
request is complete, or until the connection closes. So the idle timer cannot
fire while the head of a request arrives. The time between two requests on one
connection is not in flight.

A connection gets 10 seconds to send the whole head of each request, from the
accept or from the end of the answer before it (the header read timeout). Then
the daemon closes the connection with no answer, and logs that it did. A client
sends its head as soon as it connects, and waits 10 seconds for the head of the
answer. So a head that takes longer comes from no client that still waits. A
connection that stays open and sends nothing, or that stalls in its request
line, keeps the daemon from idle exit for 10 seconds at most. It holds a file
descriptor of the daemon for no longer.

A client that stops reading its answer holds its request in flight for as long
as it does not read. The daemon sets no deadline on a body. A reader that pauses
on purpose, such as a video player that the person pauses, looks the same as one
that stopped for good, and the pause must not break its stream. One kind of
client cannot finish at all. A client that writes its whole body to the echo
route before it reads the answer waits forever once the socket buffers fill. It
holds the daemon from idle exit until the client is killed. A client of the echo
route must write and read at the same time.

```text
on lease opened or request accepted:
    cancel the idle timer
on lease closed or request finished:
    if leases == 0 and in_flight == 0:
        start the idle timer
on daemon ready:
    if leases == 0 and in_flight == 0:
        start the idle timer
on idle timer fired:
    shut down
```

Only a daemon in exit-when-idle mode acts on the idle timer. The idle timer is
10 seconds by default. `--idle-timer <duration>` changes it, and tests use a
short value. A series of one-shot commands keeps an auto-started daemon warm if
each command arrives within the idle timer. No lease is necessary for that.

This idle rule is a first version. It will change as use shows its limits.

A daemon in foreground mode ignores the idle rule. It runs until it gets a
signal. A person who watches the logs in one terminal does not lose the daemon
while they read.

## Reaching the Daemon

The daemon listens on a Unix domain socket in the runtime directory. The runtime
directory holds the files of one daemon instance: the socket `sapling.sock`, the
lock file `sapling.lock`, and the logs. When `SAPLING_RUNTIME_DIR` is set, it
also holds `data`, the data directory of the instance. See
[The Data Directory](#the-data-directory).

The client and the daemon find the runtime directory by the same rule. An
environment variable that is empty counts as not set.

1. If `SAPLING_RUNTIME_DIR` is set, use it. It must be an absolute path.
2. Else, if `XDG_RUNTIME_DIR` is set, use `$XDG_RUNTIME_DIR/sapling/`.
3. Else, use `sapling-<uid>/` in `$TMPDIR`, or in `/tmp` if `TMPDIR` is not set.

`XDG_RUNTIME_DIR` belongs to one user. It is private to that user, it is on a
memory file system, and the system clears it at logout. It gives one daemon for
each user session with no configuration.

The daemon creates the runtime directory if it does not exist, with mode `0700`.
It does not create parent directories. The socket gets mode `0600`.

Before the client or the daemon uses a runtime directory, each makes sure that
the current user owns it. Each also makes sure that its mode gives no permission
to the group or to others. If not, the command exits with code `78` and names
the directory. The fallback path in `/tmp` needs this rule, because another user
can create that directory first. The rule also protects `sapling daemon stop`,
which reads a process id from the directory.

`SAPLING_RUNTIME_DIR` is an environment variable, not a flag. A client passes
its environment to the daemon it starts, and a test passes its environment to
every command it runs. The override is the Sapling form of the Chrome
`--user-data-dir` flag. Each value is a separate, isolated Sapling
instance.[^chrome]

A socket path on Linux must fit in 108 bytes with its terminating null, so the
path can have at most 107 bytes. Test directories can be long. The client and
the daemon both measure the socket path before they use it. If the path is too
long, each exits with code `78` and an error that names the path and the limit.

### Parallel Tests

`sapling status` describes the daemon of the runtime directory that the caller
resolves. It never lists other daemons. A list needs a registry that all daemons
write to. That registry joins instances that must stay isolated.

A test harness gives each test its own short temporary runtime directory. Each
test then reaches only its own daemon. No test reaches the daemon of the
developer. At the end of each test, the harness runs `sapling daemon stop`. If a
test crashes before that, the kernel ends its leases, and its auto-started
daemon exits after the idle timer.

_As a developer who runs the test suite in parallel, I want each test to get its
own daemon, so that tests do not interfere with each other or with my daemon._

> The harness sets `SAPLING_RUNTIME_DIR` to a new temporary directory for each
> test. Each test starts its own daemon with auto-start. The daemon of the
> developer, in `$XDG_RUNTIME_DIR/sapling/`, sees no request.

## One Daemon at a Time

PDD000 makes the daemon the owner of the storage of the device. This design
enforces one daemon for each runtime directory with an instance lock. The
instance lock is an exclusive `flock` on `sapling.lock`. The daemon that holds
the lock owns the runtime directory and its socket.

The daemon unlocks the lock at the end of a graceful stop. If the daemon exits
in a different way, the kernel releases the lock when the file closes. A stale
lock cannot exist. The daemon writes its process id into the lock file for
diagnostics and for `sapling daemon stop`. No decision about ownership reads
that process id.

The lock file stays on disk after the daemon exits. Only the lock on it goes
away. A `flock` belongs to an open file, not to a path. Assume that a daemon
deletes the lock file on exit. A new daemon then locks a new file at the same
path, while an old process can still hold a lock on the deleted file. Two
daemons each hold "the" lock.

An attempt to connect cannot safely tell a stale socket from a live one. Two
daemons can both find no listener, both delete the socket, and both bind.
Auto-start makes that race common, so this design uses the lock.

A daemon also holds one data directory, with a second lock, the data lock. See
[The Data Directory](#the-data-directory).

The daemon starts in this order:

1. Take the instance lock, without a wait.
2. Resolve the data directory, create it if it does not exist, and apply the
   safety rule.
3. Take the data lock, without a wait. If the lock is held, try again for up to
   one second.
4. Delete a socket file that a crashed daemon left behind.
5. Bind the socket and listen.
6. Log that the daemon is ready.

If the instance lock is held, the daemon does not start. It exits with code
`75`. A daemon in foreground mode prints an error that names the process id and
the runtime directory of the running daemon. A daemon in exit-when-idle mode
exits with no message, because the loss is normal.

_As a person whose daemon already runs, I want a second `sapling daemon start`
to fail with a clear message, so that I know which daemon serves me._

> The person runs `sapling daemon start` while a daemon runs. The command prints
> "a daemon is already running (pid 41237, runtime dir /run/user/1000/sapling)"
> and exits with code `75`. The first daemon continues and changes nothing.

The retry in step 3 has a reason. A crash releases both locks, but the kernel
does not promise an order. A daemon that gets the instance lock can find the
data lock still held for a short time by a daemon that crashed. If the data lock
is still held after one second, the daemon exits with code `78`. A daemon that
exits at step 2 or step 3 reports the error as "Two Modes" says. In foreground
mode, it writes the error on standard error. In exit-when-idle mode, it writes
the error in its log file.

A data directory that another daemon holds, an overlap, is a mistake in the
configuration. It does not go away if the client waits. That is why the code is
`78` and not `75`. Code `75` means that another daemon won a race for the same
runtime directory, which is normal.

> The person runs `sapling daemon start` with `SAPLING_DATA_DIR` set to the data
> directory of a daemon that runs in another runtime directory. The command
> prints "the data directory /home/ana/.local/share/sapling belongs to another
> daemon (pid 41237, runtime dir /run/user/1000/sapling)" and exits with code
> `78`. The first daemon continues and changes nothing.

### The Data Directory

The data directory is where a daemon keeps what it stores, apart from the
runtime directory. A runtime directory can be on a memory file system that the
system clears at logout, and stored data must outlast that. Storage is not safe
for two processes, so a daemon holds one data directory, and no other daemon can
share it.

The client and the daemon find the data directory by one rule. If
`SAPLING_DATA_DIR` is set, it is the data directory, and it must be an absolute
path. Else, if `SAPLING_RUNTIME_DIR` is set, the data directory is `data` in the
runtime directory. So a test that sets only `SAPLING_RUNTIME_DIR` also gets its
own data directory, and cannot reach the data of the person. Else, the data
directory is `sapling` in the XDG data home of the user, such as
`~/.local/share/sapling`.

The data directory holds keys, so it gets the safety rule of the runtime
directory. The daemon creates it with mode `0700` if it does not exist. The
daemon makes sure that the current user owns it, and that its mode gives no
permission to the group or to others. If not, the daemon exits with code `78`
and names the directory. The client never creates the data directory, and never
writes to it. If the data directory exists, the client applies the same safety
rule. A data directory that does not exist passes.

The data lock is an exclusive `flock` on `data.lock` in the data directory. It
works as the instance lock does. The daemon writes its process id and its
runtime directory into the data lock file. They are for diagnostics only, as the
process id in the instance lock is. No decision about ownership reads them. A
graceful stop releases the data lock before the instance lock, so a free
instance lock after a graceful stop means a free data lock.

The routes of this design store nothing. A daemon that serves only them leaves a
data directory that holds only `data.lock`. A lock file is accepted residue. See
[No residue](#no-residue).

## The Wire

The socket carries HTTP/1.1. Routes are ordinary HTTP endpoints, and the HTTP
status tells success from failure. An agent with a way to send HTTP over a Unix
socket, such as `curl --unix-socket`, can reach each route of this design.

The daemon adopts the grammar of the Tonk HTTP API. Tonk serves that API from a
browser service worker, under `/api/`. A Tonk route that Sapling serves uses the
same path and the same meaning as in Tonk.

### Vendor Routes

The routes of this design have no Tonk counterpart. They live under
`/api/sapling/`:

- `GET /api/sapling/status`
- `POST /api/sapling/echo`
- `GET /api/sapling/lease`

The `sapling` segment is a vendor prefix. It marks these routes as specific to
the Sapling implementation and not standard. A route under `/api/sapling/` is a
candidate for standardization. If Tonk and Sapling agree on it, the route can
move to plain `/api/`. CSS vendor prefixes such as `-webkit-` work the same way.

A request that matches no route, by path or by method, gets a 404 with a
`not_found` error.

### Rules for Every Route

Five rules apply to every route. "Every response" in these rules means every
response that the router of the daemon produces:

1. A body is what its `Content-Type` says. Binary data travels as raw bytes,
   never as base64 inside JSON. Structured data is JSON.
2. The daemon reads request bodies and writes response bodies as streams. A
   route that must hold a whole body in memory says so, and sets a limit on the
   size of that body. No route in this design holds a whole body in memory.
3. `Accept` selects among the representations that a route offers. If no
   representation matches, the route answers with its default representation.
4. Errors use the Tonk error envelope. See [Errors](#errors).
5. Every response carries the header `X-Sapling-Build`, with the build id of the
   daemon.

The HTTP layer of the daemon (hyper) reads the head of each request before the
router runs. It answers a head that is not valid HTTP itself, and the router
never sees that request. These answers are the exceptions to rules 4 and 5. They
have no envelope, no body, and no `X-Sapling-Build`, and they get no request
span in the log. Their log line is in the span of their connection:

| Status | Cause                                                          |
| ------ | -------------------------------------------------------------- |
| `400`  | A request line or a header that is not valid HTTP/1.1          |
| `414`  | A URI longer than 65,534 bytes                                 |
| `431`  | A head over about 400 KiB, or with more than 100 header fields |
| none   | No whole head within 10 seconds (the header read timeout)      |

The header read timeout runs from the accept, or from the end of the answer
before, so it also closes a kept-alive connection that sends no next request.
See [When the Daemon Is Idle](#when-the-daemon-is-idle). The 400 KiB is the read
buffer of hyper, and the 100 fields are its default limit.

The daemon logs one line for each of these connections, and closes it. The
router cannot add the header or the envelope, because it never runs. The Sapling
client always sends a valid head, so it never gets one of these answers. A
client that gets one, and finds no `X-Sapling-Build`, does not warn about the
build.

A response can also fail after its head. The status and the headers are then
sent already. When a body breaks off before its end, such as when its client
goes away, the reader sees a stream that stops short. The daemon logs the break
in the span of the request. Two answers are not breaks, and get no such line.
The first is the answer to a `HEAD`, because the daemon never sends its body.
The second is a lease that its holder closes, which is the normal end of a
lease.

Rules 1 and 3 match Tonk. Tonk sends notation as raw text and blobs as raw
bytes. Its query route selects SSE when `Accept` contains `text/event-stream`,
and it falls back to JSON with no match.

Rule 2 goes past Tonk. Tonk reads each blob fully into memory, with a limit of
64 MiB on upload. A comment in its blob route says that "streaming is a later
refinement". A person who keeps a video in Sapling needs the stream. This design
puts streaming in the contract from the start.

_As a person who keeps a large video in Sapling, I want the video to stream
through the daemon, so that its size is not limited by memory._

> The foundation has no storage, so the echo route stands in for the video. A
> program sends `video.mp4` to `POST /api/sapling/echo`, and compares the answer
> with the file. The bytes come back unchanged, and the memory of the daemon
> stays flat for the whole transfer.

### The Trivial Surface

`status` returns the facts of the running daemon as JSON:

```json
{
  "build": "0.1.0+1a2b3c4",
  "pid": 41237,
  "uptimeSeconds": 312,
  "runtimeDir": "/run/user/1000/sapling",
  "dataDir": "/home/ana/.local/share/sapling",
  "socket": "/run/user/1000/sapling/sapling.sock",
  "log": "/run/user/1000/sapling/daemon.log",
  "mode": "exit-when-idle",
  "idleTimerMs": 10000,
  "leases": 1,
  "inFlight": 1,
  "fileLimit": 524288
}
```

`mode` is `foreground` or `exit-when-idle`. `dataDir` is the data directory of
the daemon, so a person can always see where their keys are. `inFlight` counts
the `status` request itself. `log` and `idleTimerMs` are null for a daemon in
foreground mode.

The field names of the vendor routes use camelCase, as the Tonk API types do. A
route that has the path and the meaning of a Tonk route keeps the field names of
Tonk, such as `revision_before`.

`echo` streams the request body back as the response body. The response has the
same `Content-Type` as the request. If the request has no `Content-Type`, the
response has `application/octet-stream`.

The echo route is a diagnostic. It proves that a client can raise a daemon and
stream a body through it. No feature builds on it, and it reads and changes no
data. A person does not need it to use Sapling.

`sapling daemon check` is the one command that uses the echo route. It takes no
argument. It sends a fixed, short body to the echo route, and makes sure that
the answer has the same bytes. It does auto-start, so it answers the question
"can this command reach a daemon?". With `--expect-daemon`, it answers the
question "does a daemon already run and answer?".

The check writes `Ping?` to standard error before it connects. It writes `Pong!`
to standard error when the answer has the same bytes. These two lines show
progress, so they go to standard error, as the progress lines of `cargo` do. The
result goes to standard output. A script that reads standard output gets only
the result.

```text
$ sapling daemon check
Ping?
Pong!
The daemon was successfully invoked.
```

If the check fails, it writes the error after `Ping?`, and then
`The daemon could not be invoked.`, both to standard error:

```text
$ sapling daemon check --expect-daemon
Ping?
sapling daemon check: no daemon running (runtime dir /run/user/1000/sapling)
The daemon could not be invoked.
```

| Result                                 | Last line                              | Exit code |
| -------------------------------------- | -------------------------------------- | --------- |
| The bytes match                        | `The daemon was successfully invoked.` | `0`       |
| No daemon runs, with `--expect-daemon` | `The daemon could not be invoked.`     | `69`      |
| The bytes of the answer do not match   | `The daemon could not be invoked.`     | `70`      |

With `--json`, the check writes no progress lines and no last line. A check that
succeeds prints `{"ok": true, "started": true}`. `started` is `false` when the
daemon already ran. A failed check prints the error envelope.

`lease` is the SSE stream from [Leases](#leases).

These routes are placeholders for capability, but not for contract. They fix the
route prefix, the streaming rule, the error envelope, and the status codes.

### Errors

The daemon adopts the Tonk error envelope:

```json
{ "error": { "kind": "not_found", "message": "no route for GET /api/nope" } }
```

`code` is an optional field for a finer reason. An error that a route of the
daemon answers uses the Tonk mapping from `kind` to HTTP status. The table shows
the kinds that this design uses, with the status of each:

| `kind`      | Status |
| ----------- | ------ |
| `router`    | 400    |
| `not_found` | 404    |
| `internal`  | 500    |

A route can also answer with a status that is not the status of its kind, such
as `409` with `router`. Its `code` then names the status, as below.

Some failed answers come from the web framework of the daemon, not from a route,
such as a body over a limit of an extractor. They have their own status and
headers, such as `413`, or `503` with `Retry-After`. These are the exceptions to
the mapping. The daemon puts such an answer into the envelope, and keeps its
status and its headers. The kind follows the class of the status: `404` is
`not_found`, another 4xx is `router`, and a 5xx is `internal`. So a `router`
error can be a `413`, and an `internal` error a `503`. If the status is not the
status of its kind, `code` names it, in the upper snake case that Tonk uses for
its codes:

```json
{
  "error": {
    "kind": "router",
    "message": "length limit exceeded",
    "code": "PAYLOAD_TOO_LARGE"
  }
}
```

Tonk does the same for the errors of an upstream service. It keeps the status of
the upstream, and puts its classification in `code`. The status tells a client
more than the kind, and the headers tell it what to do next. A `Retry-After`
that the envelope drops is advice lost. Tonk has a kind for that case,
`upstream`, but the daemon has no upstream, and a `413` is still a bad request.

The daemon makes each `code` from the reason phrase of its HTTP library. It
keeps each letter and digit, in upper case. It changes each other run of
characters to one `_`, and puts no `_` at the start or the end. Thus "Payload
Too Large" gives `PAYLOAD_TOO_LARGE`, and "I'm a teapot" gives `I_M_A_TEAPOT`.
The library follows the HTTP specifications, so the codes follow that library.
If the library changes a phrase, the code changes too. For example, RFC 9110
names `413` "Content Too Large". If the library uses that phrase, the code of
`413` becomes `CONTENT_TOO_LARGE`. A status with no reason phrase gets its
number, such as `STATUS_599`.

The daemon keeps its service after an error. A bad request affects only that
request.

## Stopping

The daemon stops when it gets `SIGINT`, `SIGTERM`, or `SIGHUP`, or when its idle
timer fires. Each stop follows the same order:

1. Delete the socket. Then refuse new connections.
2. Accept the connections that wait in the backlog. Then close the listener.
3. Send `shutting-down` to each lease holder, and close the leases. Send it also
   to each other open stream of events, in the form of that stream, and close
   the stream. A holder that reads gets the event at once. A holder that does
   not read, such as one stopped with `SIGSTOP`, can have a full socket that
   takes no more bytes. Its connection closes after 1 second, without the event.
4. Let the connections finish, for at most 5 seconds (the grace period). A
   connection that started to send its request can send the remainder in this
   time, and gets its answer. A connection that sent no byte gets 1 second to
   start its request. Then close the connections that remain.
5. Log the exit code. Close the storage, and release the data lock. Then unlock
   the instance lock, and exit with code `0`.

The socket is deleted first because a client cannot send a request again. The
body of the request can be gone already. So each client that connects must get
its answer. After step 1, a new client finds no socket. It waits for the lock,
and then starts a new daemon. A client that connected before step 1 gets its
answer, also when its connection waits in the backlog, or when it sends its
request after the stop begins.

A client sends its request immediately after it connects. So a connection that
sent no byte after 1 second is not a client with a request. The daemon does not
let such a connection hold the stop for the full grace period.

Step 4 waits until each connection has sent its answer and closed. It does not
wait until no request is in flight. The in-flight count can end while the end of
an answer is still in the write buffer of the HTTP library. See
[When the Daemon Is Idle](#when-the-daemon-is-idle). The daemon closes the
connections that remain when its async runtime shuts down, which would cut off
that end.

The task that accepts connections ends only in a stop. If it ends before one,
such as by a panic, the daemon logs it and stops in the same order, but exits
with code `70` in step 5. The listener goes with that task, so step 2 cannot
accept the connections in the backlog, and the kernel resets them. The
connections that the task accepted before it ended continue. Step 4 waits for
them, as in each stop.

These are the durations of a stop:

| Stop                                           | Duration           |
| ---------------------------------------------- | ------------------ |
| No request in flight                           | Some milliseconds  |
| A connection that sends no byte                | 1 second, at most  |
| A lease holder that does not read              | 1 second, at most  |
| A request that does not finish                 | 5 seconds          |
| Worst case, with a blocked task of the runtime | 6 seconds, at most |

In the worst case, the daemon waits 1 second for the blocked tasks of its async
runtime after the grace period. The deadline of the connect loop in "Auto-start"
is 10 seconds. That is longer than the worst stop, so a client that comes during
a stop gets a new daemon.

The lock is released last, so a new daemon never binds while the old one still
serves connections. If the daemon gets a second `SIGINT` during a stop, it exits
at once. The daemon ignores `SIGTERM` and `SIGHUP` during a stop, and the stop
runs to completion. A crash recovery at the next start removes the socket.

The daemon unlocks the file explicitly. A close alone is not sufficient. From
its fork to its exec, a child process has a copy of each file descriptor of its
parent, also one with `O_CLOEXEC`. A `flock` stays held until the last copy of
the open file closes, but an unlock releases it at once for all copies. A daemon
that dies of a second `SIGINT`, that crashes, or that gets `SIGKILL` does not
unlock. The kernel then releases the lock when the last copy of the open file
closes. If a child of the daemon is between its fork and its exec at that time,
the lock stays held until the child execs or exits. In this design, the daemon
spawns no child process.

`sapling daemon stop` stops the daemon of the current runtime directory. It does
not use HTTP, and it creates no file or directory. It works in this order:

1. If the runtime directory or the lock file does not exist, print "no daemon
   running" and exit with code `0`.
2. Test the lock with a shared, non-blocking attempt, and release it at once. If
   the lock is free, print "no daemon running" and exit with code `0`.
3. Read the process id from the lock file. Confirm that this process is the lock
   holder. On Linux, `daemon stop` opens a pidfd for the process. Then it reads
   `/proc/locks`, where the kernel lists each lock with the process that holds
   it. It looks for an exclusive `flock` of this process on the lock file. That
   list names a file by its device and inode. To learn this name, `daemon stop`
   takes a POSIX read lock on the lock file for a moment. It reads the name from
   the line of that lock in `/proc/self/fdinfo`. On Linux, a POSIX lock and a
   `flock` do not touch each other, so this lock does not disturb the holder.
   The kernel gives `/proc/locks` in pieces, and another process can release a
   lock between two pieces. One read can then leave out a lock that is held, so
   each attempt to confirm reads the list up to 8 times. If an attempt fails,
   `daemon stop` tests the lock again as in step 2, and makes another attempt.
   After it confirms the lock holder, it sends `SIGTERM` through the pidfd. If
   `daemon stop` cannot confirm the lock holder within 500 milliseconds, it
   exits with code `70` and sends no signal.
4. Wait until the lock is free, for at most 10 seconds. Then exit with code `0`.
   If the lock is still held, exit with code `70`.

A repeated stop is safe, for two reasons:

- The daemon ignores `SIGTERM` during a stop. So a second `sapling daemon stop`
  does not start a new stop. It waits in step 4 until the first stop is
  complete.
- `daemon stop` never signals an unrelated process. Step 2 alone does not make
  sure that the process id in the lock file belongs to the lock holder. A new
  lock holder takes the lock before it writes its process id. A lock holder can
  also exit between the test and the read. The confirmation in step 3 makes sure
  that the process id belongs to the lock holder.

The shared test can briefly block a daemon that starts at the same moment. That
daemon exits with code `75`, and the connect loop of its client starts another.

With `--json`, `sapling daemon stop` prints `{"stopped": true, "pid": 41237}`
after a stop, or `{"stopped": false}` if no daemon ran.

The daemon has no stop route. PDD000 says that the routes are the only input and
output of a page. So a route is in reach of each view that reaches the routes. A
stop route lets such a view stop the daemon for all the others. A signal needs a
process of the same user, outside the view.

_As a developer at the terminal, I want Ctrl-C to stop the daemon as it stops
any other program, so that the daemon behaves well in the shell._

> The developer presses Ctrl-C. The daemon logs that it shuts down, removes its
> socket, and exits. The prompt returns.

## Builds That Differ

A daemon that runs can be older than the client. A developer rebuilds, or a
person upgrades, while a daemon runs. An auto-started daemon lives on for up to
one idle timer. A daemon in foreground mode lives on until it is stopped.

Chrome handles this case as follows. When a person launches Chrome while it
runs, the new process sends its command line to the browser process that runs,
and exits. The browser process that runs can be an older build.[^chrome]

Sapling follows Chrome. The daemon that runs serves the client. The client
compares `X-Sapling-Build` with its own build id. If the two differ, the client
writes one warning to standard error and continues:

```text
warning: daemon is build 0.1.0+1a2b3c4, this client is build 0.1.0+9f8e7d6.
Restart the daemon to update it: sapling daemon stop
```

The build id is the crate version plus an identifier of the source revision. A
build from a source tree with changes that are not committed has a different
build id from a clean build. Two builds of different source have different build
ids, even at the same crate version. `sapling --version` prints the build id of
the client. The human output of `sapling status` shows the build of the daemon
and the build of the client. The routes of this design work across any two
builds.

## Diagnostics

The daemon and the client write diagnostics through the `tracing` ecosystem. The
daemon logs its lifecycle: the lock, the bind, the ready state, each lease, the
idle timer, and the stop. It logs each request in a span, and a body that breaks
off in that span too. It logs a request head that the router never sees, and an
accept that fails, such as one that finds no free file descriptor, and tries the
accept again after 1 second. If the task that accepts connections dies, the
daemon logs it, stops as for a signal, and exits with code `70`. See
[Stopping](#stopping).

Each line of the daemon is in a span that gives its process id, because a new
daemon appends to the log file of the daemon before it. Each connection gets a
span with an id, and the span of each request on it is a child of that span. The
lines of the stop are in a span of their own. The client logs each command in a
span, and each request in a child span. At `debug`, it logs each attempt of the
connect loop, each daemon that it starts, and each wait.

This design uses ecosystem crates for each part and writes no custom log code:

| Part                    | Crate                                     |
| ----------------------- | ----------------------------------------- |
| Filter                  | `tracing-subscriber`, `EnvFilter`         |
| Output to a terminal    | `tracing-subscriber`, the `fmt` layer     |
| Output to a file        | `tracing-appender`, `RollingFileAppender` |
| Writes off the hot path | `tracing-appender`, `non_blocking`        |
| A span for each request | `tower-http`, `TraceLayer`                |

For the daemon, `SAPLING_LOG` sets the filter, in the `EnvFilter` syntax. If
`SAPLING_LOG` is not set, `RUST_LOG` sets it. If neither is set, the filter is
`info`.

For the client, only `SAPLING_LOG` sets the filter. `RUST_LOG` has no effect on
the client, because many developers set it for other programs. If `SAPLING_LOG`
is not set, the client writes no diagnostics. Scripts get clean output.

The variable is in the environment, so a daemon that a client starts gets the
same filter.

A directive that does not parse, such as `sapling=bogus`, is left out. If no
directive is left, the filter is `info`, so a typo does not empty the log. The
log itself reports each directive that it left out, as a warning. The report
gets through any filter, so `hyper=warn,sapling=bogus` cannot hide its own typo.
So a daemon in exit-when-idle mode reports it in its log file, not on a standard
error that nobody reads.

A daemon in foreground mode writes to standard error. A daemon in exit-when-idle
mode has no terminal, so it writes to files in the runtime directory. The files
rotate daily, and the daemon keeps the last 7. A symbolic link, `daemon.log`,
points to the current file. `status` reports the path of that link. Only one
daemon runs at a time, so a new daemon appends to the file of the daemon before
it. If the daemon cannot open its log files, it serves without a log, and
`status` reports no log.

Two behaviors of `tracing-appender` apply. It prunes old files each time it
opens a file, and leaves room for a new one. So a daemon that starts on a day
that already has a file can leave 6 files, not 7. And it deletes a regular file
named `daemon.log` to put its link there. The other entries that Sapling keeps
in the runtime directory have other names. Examples are the socket, the lock
file, and `data`. So neither behavior loses anything that Sapling keeps.

A log line that cannot be written is lost, and the subscriber does not report
the failure on standard error. See "The Client Output".

Tonk turns on tracing with `TONK_TRACE=1` and filters with `RUST_LOG`. Sapling
uses one variable that holds a filter. That variable does both jobs.

_As a developer who looks into a daemon that exited, I want its log to stay on
disk, so that I can read what it did after it is gone._

> The developer runs `sapling status` and gets "no daemon running". The
> developer reads `daemon.log` in the runtime directory. The last lines show
> that the idle timer fired and the daemon shut down.

## The Client Output

The client serves two readers with one contract. By default, a command prints
short text for a person. With `--json`, it prints the response body of the
daemon unchanged. If the body does not end with a newline, the client adds one.
Then the prompt of a shell starts on a line of its own. The JSON output is the
wire contract, so no second form can drift from it. Tonk wraps its CLI JSON in a
versioned envelope, because the Tonk CLI has no wire. Sapling does not need that
envelope.

A command that reads a stream of server-sent events is an exception. With
`--json`, it prints each event on one line as the event arrives, with the
`data:` prefix removed.

The client can fail before a daemon answers, or before any byte of the result
reaches standard output. With `--json`, the client prints these errors in the
same envelope that the daemon uses, with these kinds:

| `kind`        | Cause                                                              |
| ------------- | ------------------------------------------------------------------ |
| `unavailable` | No daemon runs, or none became available in time                   |
| `runtime_dir` | The runtime directory is unsafe, or the socket path is too long    |
| `data_dir`    | The data directory is unsafe, or it belongs to another daemon      |
| `io`          | A local IO failure, such as a read from standard input             |
| `internal`    | The client failed, or a service sent data that breaks its contract |

An agent reads one error shape and never has to find out which process produced
it. If the client cannot write to standard output, it writes the error to
standard error.

A command whose result is raw bytes writes them to standard output, with or
without `--json`, and adds no newline. The bytes are the result. With `--json`,
only its errors take the JSON form. An error can occur after some bytes are on
standard output. Then the error goes to standard error, also with `--json`. A
reader cannot separate an envelope from the raw bytes before it.
`sapling daemon stop` has no daemon response, so its JSON output is the small
object in [Stopping](#stopping). `sapling daemon check` reads the echo route
itself, so its JSON output is the small object in
[The Trivial Surface](#the-trivial-surface).

Warnings, such as a build that differs, go to standard error. Standard output
holds only the result.

The exit code tells success from failure in both modes:

| Code | Meaning                                                                                                            |
| ---- | ------------------------------------------------------------------------------------------------------------------ |
| `0`  | Success                                                                                                            |
| `1`  | The daemon refused the request with a 4xx status. Tonk: parse error.                                               |
| `2`  | Reserved. Tonk: analysis error.                                                                                    |
| `3`  | Reserved. Tonk: commit error.                                                                                      |
| `4`  | A local IO failure. Tonk: IO error.                                                                                |
| `64` | Bad flags or arguments                                                                                             |
| `69` | No daemon, or no other service that the command needs, is available, such as a peer that holds the bytes of a file |
| `70` | The daemon failed with a 5xx status, or the client failed internally                                               |
| `75` | A daemon already runs                                                                                              |
| `76` | A service sent data that breaks its contract, such as bytes of a file that do not verify against its hash          |
| `78` | A configuration that cannot work. See below.                                                                       |

A `503` whose `code` says that no peer that holds the bytes of a file answered
exits with `69`, and not with `70`. The fault is a peer that is offline, and not
the daemon.

Code `78` means one of three faults. The runtime directory or the data directory
is unsafe. The socket path is too long. Or the data directory belongs to another
daemon.

Codes `1` to `4` keep the meanings that the Tonk CLI gives them. Codes `64` and
up come from the BSD `sysexits` convention: `EX_USAGE`, `EX_UNAVAILABLE`,
`EX_SOFTWARE`, `EX_TEMPFAIL`, `EX_PROTOCOL`, and `EX_CONFIG`. They sit far from
the Tonk range, so the two tables do not collide if Tonk adds codes. A usage
error exits with `64`, not with `2`, which is the default of the `clap` parser.

When a write fails, these rules give the exit code:

- The reader of standard output can close its end, as `head` does after it reads
  enough. Then a write to standard output fails with `EPIPE`. The command stops
  quietly, and writes no error. A command that succeeded exits with code `0`. A
  command that failed keeps its failure code. The exit code cannot show whether
  the reader got all of the output.
- Any other failed write to standard output, such as to a full disk, is a local
  IO failure. The command writes the error to standard error, and exits with
  code `4`.
- A failed write to standard error does not change the exit code. The command
  ignores the failure.

_As an agent that works with a person, I want the CLI output to be the contract
of the daemon, so that what I parse is what the daemon said._

> The agent runs `sapling status --json` and reads the body. It branches on the
> exit code. A person runs `sapling status` and reads a few lines of text.

## Where Sapling Differs from Tonk

PDD000 requires that each difference from Tonk is explicit and has a reason.
This design has three:

- The Sapling CLI is a client of a daemon. The Tonk CLI opens storage directly
  and runs no daemon. PDD000 makes the daemon the one process that owns storage,
  so every other process goes through it.
- Bodies stream. Tonk reads each body fully into memory. A person keeps large
  files, such as video, and the stream keeps memory flat.
- The daemon has routes under `/api/sapling/`. Tonk has no process to manage, so
  it has no need for these routes. The vendor prefix keeps them apart from the
  shared grammar.

## Ground Truth

These facts bound the design. Each has a source in [References](#references).

- Rust `std::fs::File::try_lock` is stable since Rust 1.89. On Unix it calls
  `flock` with `LOCK_EX` and `LOCK_NB`. On Windows it calls `LockFileEx`.
  `File::unlock` releases the lock at once. Without an unlock, the lock is
  released when the file closes.
- A `flock` belongs to an open file, not to a path. A lock on a deleted file
  does not block a lock on a new file at the same path.
- A `flock` stays held until an unlock, or until the last file descriptor of the
  open file closes. A child process gets a copy of each file descriptor at its
  fork, and `O_CLOEXEC` closes that copy only at its exec.
- `tokio::net::UnixListener` implements the `Listener` trait of axum 0.8, so
  `axum::serve` accepts a Unix socket directly.
- hyper 1 answers a request head that is not valid HTTP before it calls the
  service: `400` for a malformed line or header, `414` for a URI over 65,534
  bytes, and `431` for a head over its read buffer. The answer has no body.
- The HTTP/1 server of hyper 1 has a header read timeout only when it has a
  timer. `axum::serve` sets no timer, so it has no header read timeout.
- The Tonk error for an upstream service keeps the status of the upstream, and
  carries its classification in `code`.
- The `reqwest` 0.13 client can send all requests through one Unix socket, with
  `ClientBuilder::unix_socket`. This is available on Unix only. It gives the
  caller no access to the socket, so a failed write of the body fails the
  request, also when the answer has arrived.
- The HTTP/1 client connection of hyper 1 runs over any socket that the caller
  opens and wraps. It reads the head of an answer while it still sends the body
  of the request.
- A Unix socket path on Linux has a limit of 108 bytes, with the terminating
  null.
- Since systemd 240, the default hard limit for open files is 512K and the soft
  limit is 1024. The soft limit stays low only for programs that use `select()`.
- `tracing-appender` rotates files by time, not by size. Its `max_log_files`
  keeps the last n files. Its `latest_symlink` keeps a link to the current file.
- The Tonk HTTP API runs in a browser service worker. No native process serves
  it.
- The Tonk error envelope is `{"error":{"kind","message","code"?,"range"?}}`.
- The Tonk blob routes carry raw bytes. They read the whole body into memory,
  with a 64 MiB upload limit.
- The Tonk query route selects SSE when `Accept` contains `text/event-stream`.
  With no match, it answers JSON. Tonk never answers `406`.
- The Tonk CLI exit codes are `0` for success and `1` for a parse error. Code
  `2` is an analysis error, `3` a commit error, and `4` an IO error.
- The Tonk CLI turns on tracing to standard error with `TONK_TRACE=1`, and
  `RUST_LOG` overrides its filter.

## Test Cases

Tests that depend on time use an idle timer of 200 ms. "Within one idle timer"
means within the idle timer plus one second. Each test uses its own
`SAPLING_RUNTIME_DIR` and runs `sapling daemon stop` at its end, unless the test
says otherwise.

### Boot and status

Start a daemon in foreground mode and run `sapling status`. The test is
acceptable when the daemon binds its socket and logs that it is ready. The
`--json` output must hold every field of the `status` body in
[The Trivial Surface](#the-trivial-surface). The human output must show the same
facts and the build of the client.

### Status with no daemon

Run `sapling status` in a runtime directory where no daemon runs. The test is
acceptable when the command reports that no daemon runs and exits with code
`69`. No daemon starts, and no socket or lock file appears.

### Auto-start

Run `sapling daemon check` in a runtime directory where no daemon runs. The test
is acceptable when the command starts a daemon in exit-when-idle mode, gets a
correct reply, writes `Ping?` and `Pong!` to standard error, prints
`The daemon was successfully invoked.`, and exits with code `0`. The daemon must
be the same build as the client. Run `sapling daemon check --json` again. It
must print `{"ok": true, "started": false}`.

### Expect a daemon

Run `sapling daemon check --expect-daemon` in a runtime directory where no
daemon runs. The test is acceptable when the command exits with code `69`, no
daemon starts, and the last line of standard error is
`The daemon could not be invoked.`

### Concurrent auto-start

Start 16 clients of `sapling daemon check` at the same time in one empty runtime
directory. Then run `sapling status` 16 times. The test is acceptable when every
check gets a correct reply and every `status` reports the same process id.

### Second daemon by hand

With a daemon running, run `sapling daemon start` in the same runtime directory.
The test is acceptable when the second command exits with code `75` and prints
the process id and runtime directory of the first daemon. The first daemon must
continue to serve requests.

### Recovery after a crash

Kill a daemon with `SIGKILL`, so that its socket file stays behind. Then run
`sapling daemon check`. The test is acceptable when a new daemon gets the
instance lock, deletes the old socket, binds, and serves the request.

### Idle exit

Start a daemon with `--exit-when-idle --idle-timer 200ms`. Send one request. The
test is acceptable when the daemon exits with code `0` within one idle timer.
The socket must be gone, and the instance lock must be free.

### A lease holds the daemon

Start a daemon with `--exit-when-idle --idle-timer 200ms`. Open a lease. The
test is acceptable when the first event is `leased`, and the daemon still runs
after two seconds. After the lease closes, the daemon must exit within one idle
timer.

### A crash releases a lease

Open a lease from a child process, then kill that process with `SIGKILL`. The
test is acceptable when `status` reports zero leases within one second, and the
daemon exits within one idle timer after that.

### A request in flight defers idle exit

Start a daemon with `--exit-when-idle --idle-timer 200ms`. Send a request to the
echo route whose body arrives slowly over two seconds. Repeat with a request
whose head arrives slowly over two seconds. The test is acceptable when the
response is complete and correct. The daemon must exit only after the response,
within one idle timer.

### A daemon in foreground mode ignores idle

Start `sapling daemon start` with no flags. Hold no lease and send no request
for 12 seconds, longer than the default idle timer. The test is acceptable when
the daemon still runs and answers `status`.

### Clean stop on a signal

Send `SIGTERM` to a daemon that has one open lease. Repeat with `SIGINT` and
with `SIGHUP`. The test is acceptable when the lease holder gets `shutting-down`
before its stream ends. The daemon must exit with code `0`, delete its socket,
and release the instance lock.

### A request that races a stop

Run many clients of `sapling daemon check` at the same time against daemons that
stop again and again. Stop the daemons with an idle timer of 1 ms, and then with
`SIGTERM`. A client that finds no daemon starts one. The test is acceptable when
each check gets a correct reply, and no check exits with code `70`.

### A silent connection during a stop

Open a connection to a daemon, and send nothing. Send `SIGTERM` to the daemon.
Then run `sapling daemon check`. The test is acceptable when the daemon exits
with code `0` between 1 and 2.5 seconds after the signal. The check must start a
new daemon and get a correct reply in less than 3 seconds.

### sapling daemon stop

Run `sapling daemon stop` with a daemon running. Run it again with no daemon
running, and once more in a runtime directory that does not exist. The test is
acceptable when the first run stops the daemon and exits with code `0` after the
lock is free. The second and third runs must print "no daemon running" and exit
with code `0`. The third run must create no directory. No HTTP route stops the
daemon.

### Byte echo

Send random binary data to `POST /api/sapling/echo` with no `Content-Type`. Send
the same data again with `Content-Type: image/png`. The test is acceptable when
both answers match the input byte for byte. The first answer must carry
`Content-Type: application/octet-stream`, and the second must carry
`Content-Type: image/png`.

### Large echo with flat memory

Send a 1 GiB body to `POST /api/sapling/echo`. The test is acceptable when the
answer matches the input byte for byte. The peak resident memory of the daemon
(`VmHWM` in `/proc/<pid>/status`) must grow by less than 64 MiB during the
transfer.

### Isolation between runtime directories

Run two tests in parallel, each with its own `SAPLING_RUNTIME_DIR`. The test is
acceptable when each test reaches only its own daemon. The default runtime
directory must not change.

### Fallback and ownership of the runtime directory

Unset `XDG_RUNTIME_DIR` and `SAPLING_RUNTIME_DIR`, and set `TMPDIR` to a new
temporary directory. Set `SAPLING_DATA_DIR` to another new temporary directory.
With this, the test does not resolve the data directory of the developer. The
daemon of the developer holds that directory. Start a daemon. Then give a
runtime directory mode `0755` and start a daemon in it. The test is acceptable
when the first daemon uses `$TMPDIR/sapling-<uid>/` with mode `0700`. The second
daemon, and a client in that directory, must exit with code `78` and name the
directory.

### Socket path too long

Set `SAPLING_RUNTIME_DIR` to a path that makes the socket path 108 bytes or
longer. Run `sapling daemon start`, and then `sapling daemon check`. The test is
acceptable when both exit with code `78` and an error that names the path and
the limit.

### Builds that differ

Run a client against a stub HTTP server on the socket that answers with a
different `X-Sapling-Build`. The test is acceptable when the client writes one
warning to standard error and completes the request. Standard output must not
contain the warning, with or without `--json`.

### Output modes

Run `sapling status` with and without `--json`. The test is acceptable when the
default prints text for a person, and `--json` prints the response body of the
daemon unchanged. Run `sapling status --json` with no daemon. It must print an
error of kind `unavailable` in the Tonk envelope.

### Unknown route

Send `GET /api/sapling/nope`, then `DELETE /api/sapling/status`. The test is
acceptable when both answer 404 with a `not_found` error in the Tonk envelope.
The daemon must serve the next request normally.

### A request head that is not HTTP

Send a request line that is not HTTP. Then send a head of 500 KB, a URI of 70
KB, and a head with 101 header fields. The test is acceptable when the answers
are `400`, `431`, `414`, and `431`, and none carries `X-Sapling-Build`. The
daemon must log the first, and serve the next request normally.

### A request head that stalls

Open a connection, send part of a request line, and send nothing more. The test
is acceptable when the daemon closes the connection with no answer between 10
and 12 seconds after the connect, and logs that it did. Repeat against a daemon
with `--exit-when-idle --idle-timer 200ms`. It must exit within one idle timer
after it closes the connection.

Send one whole request on a connection, read its answer, and keep the connection
open with nothing more. The daemon must close it between 10 and 12 seconds after
the answer, and log that it did.

### A break-off in the log

Send `HEAD /api/sapling/status`. Open a lease, and close it from the holder. The
test is acceptable when the log has no break-off line for either. Close a
request to the echo route before its answer ends. Its span must get a break-off
line.

### An accept that fails

Start a daemon with a limit for open files of 32, soft and hard, and open 32
connections that send nothing. The test is acceptable when the daemon logs that
it cannot accept, at most once a second. Once the connections close, the daemon
must serve the next request.

### The accept task dies

Send 300 KB to the echo route, and read only the head of the answer. Wait until
the in-flight count ends, and kill the task that accepts connections. Then stop
the daemon, and read the rest of the answer after 300 milliseconds. The test is
acceptable when the stop deletes the socket and ends with code `70`, and the
client gets the whole answer. There is no way to kill that task from outside, so
this test runs in the unit tests of the daemon. It aborts the task, and shuts
down the async runtime as the daemon does.

### A lease holder that does not read during a stop

Open a lease, stop reading it until its socket is full, and stop the daemon. The
test is acceptable when the daemon closes the lease 1 second after the stop
begins, not after the grace period.

### Accept falls back

Send `GET /api/sapling/status` with `Accept: text/plain`. The test is acceptable
when the daemon answers with JSON and a 200 status, not with 406.

### Exit codes

Cause each failure in the exit code table that the CLI can reach: a bad flag, no
daemon, a second daemon, and an unsafe runtime directory. Run the client against
a stub server that answers 400 and 500 for the others. The test is acceptable
when each case exits with the code that the table gives.

Do each case again with a standard output that has no reader. Each case must
keep its code, and a success must exit with code `0`. Do each case again with a
full standard output. A command that writes to standard output must exit with
code `4`. Do each case again with a full standard error. Each case must keep its
code. No case can end in a panic.

### An answer that comes before the whole body

Use the client of Sapling to send a large body to the echo route of a stub
server. The stub answers `503` after the first MiB of the body, and then closes
the connection. The test is acceptable when the client reports the envelope of
the stub as the answer, which maps to exit code `70`. Against a stub that closes
with no answer, the client must fail with exit code `70` and not wait.

### Command index

Run bare `sapling` and `sapling -h`. The test is acceptable when both print the
same command index and exit with code `0`. Neither starts a daemon.

### Log output

Auto-start a daemon, send requests, and let it exit when idle. The test is
acceptable when `daemon.log` in the runtime directory links to a file that holds
the lifecycle events and a span for each request. Run a client with builds that
match, with `RUST_LOG=debug` set and `SAPLING_LOG` not set. Its standard error
must be empty.

### Limit for open files

Start a daemon under a soft limit for open files that is below the hard limit.
The test is acceptable when `status` reports the hard limit as `fileLimit`, and
the daemon logs the value.

### No residue

Run the integration suite. The test is acceptable when the suite passes, and no
daemon process or socket stays behind after it ends. Lock files can stay,
unlocked.

## References

- [Sapling] - the product overview. It makes the daemon the owner of storage and
  names the CLI for people and agents.
- [Tonk] - the reference runtime. This design adopts its route grammar, error
  envelope, and exit codes. All Tonk sources below are at commit `f4f2d8b`.
  - [Tonk router] - the HTTP API of the service worker.
  - [Tonk errors] - the error envelope and the status for each kind.
  - [Tonk blob route] - raw bytes in and out, fully in memory.
  - [Tonk query route] - SSE selected by `Accept`.
  - [Tonk CLI exit codes] - the exit code table.
  - [Tonk CLI tracing] - `TONK_TRACE` and `RUST_LOG`.
  - [Tonk CLI structure] - one index, one vocabulary. Bare `tonk` prints the
    index.
- [Chromium multi-process architecture] - one channel for each renderer process,
  and the reuse of processes.
- [Chromium process singleton] - the singleton lock and socket, and how a second
  launch sends its command line to the first. At Chromium commit `f6acbf8`.
- [Chromium user data directory] - the `--user-data-dir` flag. At Chromium
  commit `f6acbf8`.
- [Chrome background mode] - the policy that starts Chrome at sign-in and keeps
  it running after its windows close. At Chromium commit `f6acbf8`.
- [File descriptor limits] - the systemd defaults and the advice to raise the
  soft limit.
- [unix(7)] - the Unix domain socket and the size of `sun_path`.
- [flock(2)] - a lock belongs to an open file description.
- [std File::try_lock] - the file lock in the Rust standard library.
- [axum Listener] - `axum::serve` over a `UnixListener`.
- [reqwest unix_socket] - an HTTP client over a Unix socket.
- [interprocess] - local sockets on Unix and named pipes on Windows. It is a
  candidate for a port to Windows.
- [tracing] - the diagnostics ecosystem.
- [tracing-subscriber] - the filter and the terminal output.
- [tracing-appender] - the file output and its rotation.
- [tower-http TraceLayer] - a span for each HTTP request.
- [sysexits] - the BSD exit code convention.

[^chrome]:
    The process model of this design copies the Chrome web browser. Chrome has
    one browser process and many renderer processes. The browser process holds
    one `RenderProcessHost`, and one IPC channel, for each renderer process.
    When too many processes exist, Chrome puts new tabs in renderer processes
    that already run. So a person can have many tabs open while the browser
    holds a bounded number of channels ([Chromium multi-process architecture]).
    On Linux, Chrome keeps a single instance with a `SingletonLock` and a
    `SingletonSocket` in the user data directory. A second launch sends its
    working directory and command line to the running browser process, then
    exits ([Chromium process singleton]). The `--user-data-dir` flag selects a
    different user data directory, and so a separate, independent instance
    ([Chromium user data directory]). Chrome also has an optional background
    mode. In that mode, "a process is started on OS sign-in and keeps running
    when the last browser window is closed". Background mode is off unless a
    policy or the person turns it on ([Chrome background mode]). The keep-alive
    policy that this design leaves out is the Sapling form of that mode. The
    Sapling lease holds one file descriptor for each client process. The systemd
    default soft limit for open files is 1024, and the hard limit is 512K. The
    soft limit stays at 1024 only for programs that use `select()`. systemd
    advises a program that needs more to raise its soft limit to the hard limit
    at startup ([File descriptor limits]). The daemon uses epoll through tokio,
    not `select()`, so that advice applies to it.

[Sapling]: ./PDD000%20Sapling.md
[Tonk]: https://github.com/tonk-labs/tonk
[Tonk router]:
  https://github.com/tonk-labs/tonk/blob/f4f2d8bdc4bed3950a76f8e65e00a23e00f51b11/rust/tonk-worker/src/router.rs
[Tonk errors]:
  https://github.com/tonk-labs/tonk/blob/f4f2d8bdc4bed3950a76f8e65e00a23e00f51b11/rust/tonk-worker/src/error.rs
[Tonk blob route]:
  https://github.com/tonk-labs/tonk/blob/f4f2d8bdc4bed3950a76f8e65e00a23e00f51b11/rust/tonk-worker/src/router/blob.rs
[Tonk query route]:
  https://github.com/tonk-labs/tonk/blob/f4f2d8bdc4bed3950a76f8e65e00a23e00f51b11/rust/tonk-worker/src/router/query.rs
[Tonk CLI exit codes]:
  https://github.com/tonk-labs/tonk/blob/f4f2d8bdc4bed3950a76f8e65e00a23e00f51b11/rust/tonk-cli/src/lib.rs
[Tonk CLI tracing]:
  https://github.com/tonk-labs/tonk/blob/f4f2d8bdc4bed3950a76f8e65e00a23e00f51b11/rust/tonk-cli/src/bin/tonk.rs
[Tonk CLI structure]:
  https://github.com/tonk-labs/tonk/blob/f4f2d8bdc4bed3950a76f8e65e00a23e00f51b11/plan/cli-structure.md
[Chromium multi-process architecture]:
  https://www.chromium.org/developers/design-documents/multi-process-architecture/
[Chromium process singleton]:
  https://github.com/chromium/chromium/blob/f6acbf84656711f0de79aa2e1e883b7714311619/chrome/browser/process_singleton_posix.cc
[Chromium user data directory]:
  https://github.com/chromium/chromium/blob/f6acbf84656711f0de79aa2e1e883b7714311619/docs/user_data_dir.md
[Chrome background mode]:
  https://github.com/chromium/chromium/blob/f6acbf84656711f0de79aa2e1e883b7714311619/components/policy/resources/templates/policy_definitions/Miscellaneous/BackgroundModeEnabled.yaml
[File descriptor limits]: https://0pointer.net/blog/file-descriptor-limits.html
[unix(7)]: https://man7.org/linux/man-pages/man7/unix.7.html
[flock(2)]: https://man7.org/linux/man-pages/man2/flock.2.html
[std File::try_lock]:
  https://doc.rust-lang.org/std/fs/struct.File.html#method.try_lock
[axum Listener]: https://docs.rs/axum/0.8/axum/serve/trait.Listener.html
[reqwest unix_socket]:
  https://docs.rs/reqwest/0.13/reqwest/struct.ClientBuilder.html#method.unix_socket
[interprocess]: https://docs.rs/interprocess/2.4.4/interprocess/
[tracing]: https://docs.rs/tracing
[tracing-subscriber]: https://docs.rs/tracing-subscriber
[tracing-appender]: https://docs.rs/tracing-appender/0.2.5/tracing_appender/
[tower-http TraceLayer]:
  https://docs.rs/tower-http/latest/tower_http/trace/struct.TraceLayer.html
[sysexits]: https://man.freebsd.org/cgi/man.cgi?query=sysexits
