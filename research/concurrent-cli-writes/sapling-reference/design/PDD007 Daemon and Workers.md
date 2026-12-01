# Daemon and Workers

This design divides Sapling into a small privileged daemon and many sandboxed
workers. The daemon holds the keys, the storage, and the network. A worker runs
the guest kernel for one subject. The guest kernel is one Wasm component: the
software that reads and writes the trees of a space, with Dialog DB inside it.
The two sides meet at a contract in WIT, the interface language of the Wasm
Component Model ([Wasm Components]). This design calls that contract the world.

The cooperating system is the name of this shape. Each space carries the guest
kernel that it needs. The software that a person installs is a small daemon that
boots each guest kernel from its space. This design lays its foundation. The
boot protocol, one of the specifications that PDD000 names, says how. The
bootloader, a part of the daemon, finds the guest kernel that the cells of a
subject name, and boots it. Sapling also carries a built-in guest kernel in its
executable. It is the seed of each new subject, and the guest kernel of the
device domain.

PDD000 ([Sapling]) names four roles: the daemon, the worker, the frame, and the
page. It also names five specifications. This design starts the first of those
five: "the interface between the daemon and a worker". It says what runs in the
daemon and what runs in a worker. It says how a client reaches a worker, how
long a worker lives, how a worker is sandboxed, and what a worker costs to
start.

The first idea of the design is this: the daemon never reads the trees of a
space. It serves cells and blocks. It knows the internal layout of a block only
to support a compression or storage configuration that a guest kernel
negotiates. A guest kernel reads trees. So a space can change its
guest kernel without an update to Sapling.

The rest of the series builds on four more ideas:

1. The authority of a worker comes only from what the daemon gives it at boot.
   The worker has no other authority.
2. An effect that needs a key is a request to the daemon. The worker asks, and
   the daemon checks the request and does the effect.
3. The behavior of a domain is data that the guest kernel reads. Code is only
   for what that data cannot express.
4. A request with a lasting effect first records what the person asked for. So a
   crash or a timeout leaves no change that is half done.

In a web browser, the chrome is the frame, tabs, and settings that the browser
draws around the content of web pages. In Sapling, the device domain and the
persona domain of this design make up the chrome. The space domain makes up the
content.

The design builds on PDD001 ([CLI and Daemon Foundation]) to PDD006 ([Sharing
and Direct Sync]). Those designs say what Sapling does. This design says where
each part of Sapling runs.

## Goals

- The daemon holds every key, the storage, and the network of the device, and
  runs no code from a space.
- The daemon reads and writes a space only as memory cells and archive blocks.
  It never reads the tree of a space. It knows the internal layout of a block
  only to support a compression or storage configuration that a guest kernel
  negotiates.
- The daemon keeps what it needs to know in a device index of its own.
- A worker runs the guest kernel in one domain: the device, one persona, or one
  persona in one space.
- A worker holds no key. The daemon derives the session key of each worker,
  holds it, and signs with it for the worker.
- A client reaches a worker on a socket that the daemon hands over. The daemon
  is not on the data path after that.
- A worker that escapes its Wasm sandbox reaches nothing but its socket to the
  daemon, and the files that the daemon hands to it to read.
- A worker that crashes, or that uses too much memory or CPU, harms no other
  worker and never stops the daemon.

## Non-goals

- The boot protocol: how a subject names its guest kernel by hash, and how the
  bootloader finds it in the cells of the subject. The boot protocol also says
  how a device adopts a new guest kernel for a subject. This includes the
  install of the built-in guest kernel into a new space or a new persona space
  at genesis, and the guest kernel of a persona space.
- The sync of the persona space across the devices of the persona.
- The views of the device domain and the persona domain. This design gives those
  domains their workers. What they show is for a later design.
- How the frame tells chrome from content, and how the frame draws a prompt that
  asks the person to approve.
- Custody of keys: where each key lives, and how it is protected at rest. The
  daemon holds the keys. This design does not say where.
- A proxy in the daemon for clients that cannot receive a file descriptor, a
  socket path for each worker, and a bridge command in the CLI for debugging.
- Platforms other than Linux and macOS.
- A gate on the daemon socket that is stronger than its mode, such as one that
  reads the credentials of the peer of the socket.
- A zygote that forks each worker, and a cgroup for each worker that bounds the
  memory of its sockets and pipes.
- Values for limits: the memory ceiling of a worker, the CPU weight, the expiry
  of a session, and the grace time before a stop. Another value is the count of
  crashes that marks a space as failing. Engineering sets these, with
  measurements.

## Vocabulary

This design uses the words of PDD000 to PDD006, and adds these:

| Word            | Meaning                                                                                              |
| --------------- | ---------------------------------------------------------------------------------------------------- |
| guest kernel    | The Wasm component that a worker runs. One guest kernel serves every domain.                         |
| built-in        | Of the guest kernel: the one that Sapling carries in its executable.                                 |
| bootloader      | The part of the daemon that finds the guest kernel of a subject, and boots it.                       |
| world           | The WIT contract between the daemon and the guest kernel: what the guest kernel imports and exports. |
| embedder        | The native code in a worker process that instantiates the guest kernel and serves its imports.       |
| domain          | The kind of a worker: device, persona, or space.                                                     |
| device domain   | The one worker that serves the device: the list of personas.                                         |
| persona domain  | The worker of a persona in its own persona space.                                                    |
| space domain    | The worker of a persona in a space that is not its persona space.                                    |
| subject         | The repository that a worker reads and writes as its own: a persona space or a space.                |
| index layer     | One repository of the device index.                                                                  |
| sync            | The export that the daemon calls when a watched cell of a peer changes.                              |
| session key     | The key that the daemon derives for a worker. It is never in the worker process.                     |
| compile process | A process with no authority that compiles one component to machine code.                             |
| zygote          | A process that the daemon starts early, from which it forks workers.                                 |
| failing         | Of a persona in a space: the worker crashed too often, and the daemon does not start it.             |

The word "runtime" alone does not occur in this design. The guest kernel is the
component. Sapling is the executable, in each of its modes.

A chain, as in PDD003, is a list of UCAN delegations. A chain proves that its
last audience has an authority over a subject.

This design writes P for a persona, S for a space, D for the device peer of P on
this device, and K for the session key of a worker. The system of the storage is
the registry key of PDD004. The boot protocol is the specification, named in
PDD000, of how the bootloader finds and starts the guest kernel of a subject.
This design does not cover it.

## The Parts

```text
                           ┌──────────────────── daemon ────────────────────┐
  CLI, frame ── socket ──▶ │ routes: status, echo, lease, grant, open       │
                           │ device index ── key store ── storage of spaces │
  peers ─── iroh / QUIC ─▶ │ responder ── watches ── peer protocol          │
                           └───┬───────────────┬──────────────────┬─────────┘
                    native link│               │                  │
             ┌─────────────────┴──┐  ┌─────────┴──────────┐  ┌────┴───────────────┐
             │ device domain      │  │ persona domain (P) │  │ space domain (P,S) │
             │ embedder           │  │ embedder           │  │ embedder           │
             │  └ guest kernel    │  │  └ guest kernel    │  │  └ guest kernel    │
             └────────▲───────────┘  └────────▲───────────┘  └────────▲───────────┘
                      │ handed-over socket    │                       │
                   frame, CLI              frame, CLI              frame, CLI
```

Each box below the daemon is one process in an OS sandbox. Each worker runs one
guest kernel. A client asks the daemon to open a domain. The daemon hands the
client one end of a socket whose other end is the worker. After that, the client
and the worker talk directly.

## Where Each Part Runs

The daemon keeps the parts of Sapling that need a key, the storage, the network,
or the device. Each part that reads a tree runs in a worker.

| Part                                          | Where it runs                                     |
| --------------------------------------------- | ------------------------------------------------- |
| Keys, and signing with a persona or space key | daemon                                            |
| The data directory, its locks, and storage    | daemon, as cells and blocks only                  |
| Reads of blocks from the stores of a stack    | the worker, when the daemon hands it the files    |
| The socket, leases, auto-start, and stopping  | daemon                                            |
| The iroh endpoint of each persona             | daemon                                            |
| The responder to peers                        | daemon                                            |
| Watches of the cells of peers                 | daemon                                            |
| The device index                              | daemon, as index layers                           |
| Grants to a client                            | daemon, by DID only                               |
| Query, subscribe, keys, and transact          | the guest kernel of the space                     |
| Pull, and the check of a revision             | the guest kernel of the space                     |
| Members and member branches                   | the guest kernel of the space                     |
| Names, petnames, and selectors                | the guest kernels of the persona and of the space |
| Contacts                                      | the guest kernel of the persona space             |
| The routes of other peers                     | daemon, the index layer of the persona            |
| The state of the device peer of a persona     | daemon, the peer state of the persona             |
| Create persona, create space, share, join     | the daemon, when a domain asks for it             |

The daemon can open a repository with Dialog DB. It opens only the repositories
that it holds itself: the index layers and the peer states. It never opens the
repository of a space or of a persona space. The Dialog DB of the daemon is
native code or a component. If it is a component, it is built into Sapling. It
never comes from storage or from a space.

## The Device Index

The device index of PDD002 ("The Device Index") is what the daemon knows with no
worker awake. This design says what it is made of. It is a set of Dialog DB
repositories in the standard layer unit, the index layers. They live on the
device and never sync. Only the daemon writes them. The entry of a persona in
the device index, as PDD006 names it, is the index layer of that persona.

The device index has one index layer for the device and one for each persona:

```text
device index layer
  persona/{P}   order, shown name (a mirror), state

index layer of persona P
  endpoint      the UDP port of the iroh endpoint of P
  space/{S}     role (owner, writer, reader), the chain from S to P,
                networked, failing, shown name (a mirror)
  peer/{D}      routes of the device peer D of another persona
```

The state of the device peer of P is not in the device index. It is in the peer
state of P, `peers/<P>`, as PDD004 "The State of the Device Peer" says. The peer
state holds the delegation from P to the device peer and the sealed key of each
space of P. It also holds the chain of each space that P joined, and the space
records. Only the daemon opens the peer state, and no worker can reach it. The
device peer writes its branch `main` as P, as a session does with the profile of
Dialog DB (`PeerBuilder::profile`). So the daemon opens no persona space to act
as a device peer. The persona space keeps neither the chain of a space that P
joined nor the routes of a peer. A persona that the device index lists with no
peer state is refused: the daemon starts no worker of the persona domain for it.

The keys in the peer state are sealed to the device peer, so a worker that read
them would get ciphertext and the metadata of keys, not keys. The design keeps
them from the persona domain all the same. The persona domain has untrusted
input and an unsafe implementation, so by the Rule of 2 (PDD000 "Principles") it
must have no high privilege. A sealed key is one step from a key: it needs only
the key of the device peer, which the same device holds. So a worker of the
persona domain reads no key that the daemon sealed.

An entry `peer/{D}` of the index layer of P is a device peer of another persona,
and its routes. These are DIDs and routes, which are public. They hold no key
material, so they stay in the index layer, which the persona domain can read.
The port of the endpoint of P is in the index layer of P too, and not in the
persona space.

A space is networked when P shared it or joined it. Then the endpoint of P
binds, as in PDD006. A space is failing when its worker crashed too often. See
[Limits and Crashes](#limits-and-crashes).

The key store of PDD002 holds the keys, and is apart from the index layers. The
persona key is in the key store, sealed to the registry key. The key of each
space is sealed in the peer state, as PDD004 says. An index layer holds no key,
no sealed key, no delegation to the device peer, and no reference to a key. A
worker that can read an index layer learns nothing about where a key lives.

A shown name in the device index is a mirror. The persona space and each space
hold the names, as PDD005 says. When a guest kernel changes a name, it tells the
daemon, and the daemon writes the mirror. With the mirror, the device domain
lists personas by name, and the persona domain lists spaces by name, with no
other worker awake. Each list of personas and of spaces comes from the device
index, with the names of its mirrors. Tonk keeps a mirror of each space name on
the profile branch for the same reason ([Tonk name mirror]).

The device index is the source of truth for the device, as PDD002 says. A
persona exists on the device if, and only if, the device index layer lists it. A
persona holds a space on the device if, and only if, its index layer lists the
space. A guest kernel can ask the daemon for a change. It cannot make the
change.

The daemon writes each value in a typed form. A DID is parsed as a DID. A role
is one of three values. A name meets the rules for names of PDD002. A route
meets the syntax of PDD006. The daemon never writes a byte string or free text
that a worker gave it.

### The Layout of the Data Directory

With the device index, the data directory of PDD002 ("Layout") holds these
entries:

| Path                 | Contents                                                                                                   |
| -------------------- | ---------------------------------------------------------------------------------------------------------- |
| `data.lock`          | The data lock                                                                                              |
| `dialog.credential`  | The credential store of Dialog DB: the registry key, the key of each index layer, and each device peer key |
| `keys`               | The key store: each persona key, sealed to the registry key                                                |
| `device/index`       | The storage directory of the device index layer                                                            |
| `personas/<P>/space` | The storage directory of the persona space of the persona P                                                |
| `personas/<P>/index` | The storage directory of the index layer of P                                                              |
| `peers/<P>`          | The storage directory of the peer state of P                                                               |
| `spaces/<S>`         | The storage directory of the space S                                                                       |
| `artifacts`          | The cache of compiled components, which the daemon alone writes                                            |

Each storage directory is in a directory for its kind: `device`, `personas`,
`peers`, or `spaces`. The DID of a persona or a space names its directory, so a
person can find the storage of any persona or space from its DID.

The directory of a persona holds the two stores that the persona domain reads:
the persona space and the index layer. The peer state holds key material, and no
worker can reach it. So the peer state is in `peers`, and not in the directory
of its persona. No directory holds a store that a worker reads beside a store
that holds key material.

Dialog DB finds a persona space and a space by their DID. So one DID names a
persona space or a space, and never both. No storage directory is named by the
DID of a device peer.

The credential store keeps each key under a name, not under a path. The registry
key has the name `index`. The key of the index layer of P has the name
`index.<P>`. Each device peer key has the DID of the device peer as its name.

[The Cache of Compiled Components](#the-cache-of-compiled-components) says what
`artifacts` holds.

## Three Domains

Each worker is in one domain. The domain decides what the worker can reach, and
what it serves.

| Domain  | Workers                        | Subject (read and write) | Also read (read only)  |
| ------- | ------------------------------ | ------------------------ | ---------------------- |
| device  | one for each device            | none                     | the device index layer |
| persona | one for each persona           | the persona space of P   | the index layer of P   |
| space   | one for each persona and space | the space S              | none                   |

One guest kernel serves each domain. A persona space and a space each hold the
guest kernel that they run, and the bootloader boots it from their cells. The
built-in guest kernel is a seed only: it goes into a new subject once, at
genesis, and the subject boots from what it holds after that. The device domain
has no subject, so it always runs the built-in guest kernel.

What each domain cannot reach is as much a part of the design:

- The device domain holds no persona space, no space, and no index layer of a
  persona. It has no network.
- The persona domain holds no index layer of another persona, no space, and no
  peer state, so no key that the daemon sealed. See
  [The Device Index](#the-device-index).
- The space domain holds no index layer and no persona space. So it cannot read
  the list of personas or the list of spaces.

The domains are tiers of privilege, in this order:

1. The device domain. It sees every persona on the device, by name and order. It
   reads only the device index layer, which only the daemon writes. So its input
   is trusted.
2. The persona domain. It sees one persona: its spaces, its contacts, and its
   names. Its input is not trusted. Only the devices of the persona write the
   persona space, and this design trusts each of them as the persona. But the
   persona space holds content that other people wrote first, such as the
   suggested name of a contact, which the persona copies in. So each persona has
   its own worker. Data that reaches persona A cannot reach persona B.
3. The space domain. It sees one space, as one persona. Its input is not
   trusted.

### Why the Domains Are Not One Stack

The three domains can be one worker, which reads the device index, each persona
space, and each space, as one stack of data. Sapling does not do this, because
such a worker reads every persona space and every space on the device. That is
the authority of the whole device, in a process that runs an unsafe
implementation on untrusted input. The Rule of 2 (PDD000 "Principles") forbids
it. It is also slow: the list of spaces then loads each space to read its name.

So each domain has a worker of its own, which reads only its own data. The
domains meet only through the daemon. They meet by what a worker asks of the
daemon and by what the daemon tells a worker. They also meet by the mirrors of
names in the device index. Tonk takes the same course. It plans one worker for
each space, with a peer that holds a delegation for that space only, and joins
the profile to its spaces by delegations, not by links (Irakli, in conversation,
2026-09-30).

### The Device Domain

_As a person, I want a window that lists my personas and lets me make a new one,
so that I can manage who I am on this device without a terminal._

> Ana opens the persona list. The frame asks the daemon to open the device
> domain. The guest kernel of the device domain reads the device index layer and
> shows `Ana` and `Work`. Ana selects "New persona", types `Club`, and confirms.
> The guest kernel asks the daemon to make the persona. The daemon makes the
> keys, writes `Club` into the device index layer, and tells the worker that it
> is done. The list shows `Club`.

The device domain runs the built-in guest kernel. It is the only domain that
always runs the built-in guest kernel. The device domain has no subject. It
keeps nothing of its own, and what it shows comes from the device index layer.

### The Persona Domain

_As a person, I want a window that lists the spaces of one persona and lets me
make and share spaces, so that I can do this with no terminal._

> Ana opens the spaces of `Ana`. The frame asks the daemon to open the persona
> domain of `Ana`. The guest kernel reads the index layer of `Ana` and the
> persona space of `Ana`. It shows `Book club` and `Recipes`, each with its name
> and its role. Ana selects "New space", types `Garden`, and confirms. The guest
> kernel records that Ana asked for `Garden`, and asks the daemon to make it.
> `Garden` is in the list at once, as pending. A moment later, it is made.
>
> Ana selects "Share" on `Book club`. The guest kernel lists her contacts from
> the persona space. Ana selects `Ben` and "Writer", and approves in a prompt, a
> window of its own that no page of her persona can reach. The guest kernel asks
> the daemon for the share, with the consent from that prompt. The window shows
> `pending`, and then `done`, with the invite.

The persona space is a repository, as PDD004 says, and the persona domain is its
worker. The guest kernel of the persona domain reads and writes the persona
space. The daemon does not read it.

The sync of the persona space across the device peers of the persona is a
non-goal of this design. The persona space holds its own guest kernel, as a
space does, and the bootloader boots it from its cells.

### The Space Domain

_As a person, I want to open a space and use it, so that my data and the
software that shows it come from the space itself._

> Ana opens `Book club` in a window. The frame asks the daemon to open the space
> domain of `Ana` in `Book club`. The daemon starts the worker with the guest
> kernel of `Book club`. The window shows the views of the space, from its
> routes.

The space domain is the content of Sapling.

## Workers

### One Binary, Four Modes

PDD001 makes the CLI and the daemon one binary. This design adds three modes to
that binary: the worker, the zygote, and the compile process. Chrome uses one
binary for its browser process and its renderers in the same way.

The daemon and its workers are always the same build. So the link between the
daemon and a worker process is not a compatibility surface. It is a private
protocol that changes with each build. The only surface that must stay
compatible is the world, between the embedder and the guest kernel.

A worker never inherits the memory of the daemon. A plain `fork()` of the daemon
copies every key in its memory into the child. So the daemon starts a worker in
one of two ways:

- It runs the binary again with `exec`, in the worker mode.
- It starts a zygote with `exec` before it loads any key, and forks each worker
  from the zygote.

Chrome on Linux does the second: "we exec the prototypical renderer at the
beginning of the browser execution" ([Chrome zygote]). The choice between the
two is for engineering. The rule is that no key of the daemon is ever in the
memory of a worker.

Sapling uses `exec` for each worker, and no zygote. The measure of
[The Cost of a Start](#the-cost-of-a-start) shows why: from the start of the
process to the time that the worker reads its boot takes about 10 ms, of a start
of about 50 ms. A zygote can save only that part. It also adds a process that
outlives each worker, and that must stay single-threaded and free of keys for
its whole life.

### The Session Key of a Worker

The guest kernel signs each revision that it commits: the head of the branch,
and the record of the revision. It signs with a session, as PDD002 "Sessions"
says. The daemon derives the session key K of each worker, and holds it in its
own memory. K is never on disk, and it is never in the worker process.

The daemon derives K in two steps. First, it derives a subject root R from the
device peer D, for the DID of the subject. Then it derives K from R, for the
hash of the guest kernel that it boots:

```text
R = derive(D, "sapling/subject@1", the DID of the subject)
K = derive(R, "sapling/session@1", the hash of the guest kernel)
```

For the device domain, the registry key takes the place of D, and the device
index layer takes the place of the subject. Dialog DB derives the session key of
a peer from the key of the peer in the same way ([Dialog DB derived session]).

Each start of one guest kernel in one subject gets the same K. An origin of
Dialog DB is the pair of a signing key and a repository. The context of each
head holds one watermark for each origin that its history ever included ([Dialog
DB context watermarks]). So a restart adds no origin to the subject. An adoption
of a new guest kernel gets a new K. So each session key names one guest kernel,
and the boot protocol finds the guest kernel of a revision from the link to its
issuer.

Dialog DB requires that each origin is "a single sequential actor" (PDD002
"Sessions"). So the daemon runs at most one worker for each key of a worker. It
starts the worker of a key only after the process of the worker before it ends.

The guest kernel signs through a call of the world. The embedder relays the call
to the daemon over the socket of the worker, and the daemon signs with K. A
fault that lets code escape Wasm into the embedder can make the same calls while
the worker runs. It cannot copy K, because K is not in the worker process.

K signs a head, a revision record, and a UCAN invocation. Dialog DB starts the
payload of a head or a revision record with a domain tag, `dialog/head@1\n` or
`dialog/revision-record@1\n`. The daemon writes the tag and the payload itself.
So each signature over a head or a revision record is over bytes that start with
a tag of Dialog DB. K signs no UCAN delegation, because a delegation from K
hands the authority of the session to a key that the guest kernel chose. K signs
no raw bytes either, because raw bytes can be a delegation in disguise. A new
kind of payload is a change to the world.

A chain to K has the shape of the grant of a client: S → P → D → K. The daemon
marks each link that it signs to a session key: the `meta` of the link holds
`sapling/session` with the value `true`. The signature of the link covers the
mark, so a guest kernel cannot remove it. The check of the daemon socket refuses
a proof with a marked link, with `403`, in each domain. A worker calls no route
of the daemon, so no client needs such a proof. The grant of a client, also the
grant over the device index layer, carries no mark.

The daemon delegates to the session key:

```text
device domain:   system of the storage  ─▶ session key   over the device index layer, /use/get
persona domain:  device peer of P       ─▶ session key   over the persona space of P
space domain:    device peer of P       ─▶ session key   over S, with the abilities of P on S
```

The abilities of P on S come from the chain from S to P in the index layer of P.
A reader persona gets a session that can read and cannot author. Each delegation
has a short expiry. The daemon renews it while the worker lives. The guest
kernel gets the current chain from `session.proofs()` each time it signs. For
the space domain, that chain is the whole chain S → … → P → D → K, so that the
guest kernel writes the chain of P into the member branch of P, and knows an
owner of S before its replica holds a member branch of one.

An expiry limits what the holder of a delegation may still do, not what it did.
The daemon judges each request against its own clock when the request comes. So
a worker gets no new access once its chain expires. An approval of the person
must be current when the daemon acts on it. The check of a revision judges
history, and reads no time, as in PDD006. So a revision that a session signed is
still placed after the session expires, and so is a revision of a member whose
share expired. This is the rule of Tonk as well: an expired session can
authorize no new request, and what it wrote stays.

In this design only the session link expires. A share and the link from a
persona to its device peer carry no expiry (PDD006), so the chain of a worker
over its subject cannot lapse above the session, and the daemon renews the
session without judging the rest of the chain again. A design that gives those
links an expiry must have the daemon judge the whole chain when it renews a
session, and stop the worker once the chain no longer holds.

A chain for the space domain has one link more than the chain of a device peer
in PDD002 and PDD006. Its links are S, P, D, and then the session key K. The
check of a revision in PDD006 allows the authority at depth 1 or 2. The issuer
of a revision is K. The chain from the authority to K passes through D. The
rules of PDD006 for depth apply to the authority, not to the issuer. So they
hold with no change.

Two things make that chain one that a reader of S finds:

- The guest kernel of the space writes the link from D to K into the member
  branch of P in S, beside the link from P to D, when it boots and before it
  commits anything, and in a join with the links of P. A renewal writes nothing
  new, since a member branch holds one link of each authority. The guest kernel
  of a reader writes it too: K signs the revisions of the member branch of P.
- The guest kernel opens S with P as the profile of its peer, so each revision
  names P as its authority. Dialog DB names the home of a peer as its authority
  by default, and the home of the peer of a worker is S, the one storage that it
  reaches.

The link from D to K is over S alone, so the path P → D → K holds up under UCAN
only under a chain from S to P: S → P for an owner, or S → owner → P for a
member that an owner added. The check of a revision of a member branch proves
that whole chain, as the check of `main` does. The links of the prefix are in
the member branch of each owner, which the puller may not hold yet, or may hold
from before the share. With no held chain from S to P, the revision is unplaced,
and the guest kernel pulls the member branch of each owner that it knows from
the same peer, as PDD006 "Lazy Refresh" does for `main`, and checks again.
Unplaced after that is a failure.

The guest kernel writes into S only the links that a reader needs to place its
revisions. These are the links of the chain to K, as above. A guest kernel can
hold other delegations, such as a grant for one act or for a resource. It keeps
each of them out of S. Each member syncs S, so a delegation in S reaches each
member, and stays in the history of S. The guest kernel holds such a delegation
in memory only while it uses it. It asks the daemon for it again when it needs
it again.

### The Boot of a Worker

```text
boot(domain, persona P?, subject S?):
    make sure that P is in the device index layer (domain is persona or space)
    make sure that S is in the index layer of P (domain is space)
    if (P, S) is failing: refuse
    component = the built-in guest kernel     (domain is device)
              | what the bootloader finds in the cells of the subject
                                                 (the boot protocol)
    artifact = the cache at (hash, engine version, engine settings)
               or else a new compile process for this one component
    make sure that the world of the component is one this daemon serves
    wait until the process of the last worker of this key ends
    start the worker (exec, or fork from the zygote), in its sandbox, with limits
    the daemon derives the session key K for the subject and the component
    the daemon signs the delegation to K, with the mark of a session link
    the embedder calls init(boot), with the session of the worker
```

The daemon decides the domain, and from it what the worker reaches. The boot
gives the worker its session and the layers of its stack. The session names the
persona, where the domain has one. It does not name the domain: the guest kernel
serves what its stack holds.

The session holds the default access of the domain, so a worker needs to ask for
nothing at boot. A worker asks for access through one call, and the daemon
grants a request inside the default access at once, with no prompt. A request
for more storage than its default needs the consent of the person. A worker can
also ask for its default access at boot, because that request costs nothing.

### When a Worker Stops

The embedder decides when its worker is idle. A worker is idle when all of these
are true:

- No client connection to the worker is open.
- No call to an export is in progress.
- No task that the guest kernel started is pending. With async in WASI 0.3, the
  embedder can see each pending task.

After a grace time, the daemon calls `shutdown` with a deadline, and the process
exits. If the deadline passes, the daemon kills the process.

The grace time adapts to each key of a worker, so that a space that wakes often
pays one cold start, not one at each wake:

- A new worker gets a grace time of 5 seconds.
- When the daemon starts the worker of a key again within 60 seconds of the time
  that the worker before it stopped when idle, the stop came too soon. The new
  worker gets twice the grace time of the worker before it, up to 60 seconds.
- A start after a longer pause gets 5 seconds again.

So a space that `sync` wakes each few seconds, or that a person queries again
and again, stays awake. A space that wakes once in a while costs its memory for
5 seconds only. The daemon keeps one stop for each key that stopped in the last
60 seconds, and no more.

Background work needs no export of its own. It is work that `init` or `sync`
starts, and that work keeps the worker awake until it ends. The world has no
`keep-alive` lease. With a lease, content can keep memory for as long as it
wants.

A worker with an open client connection counts as a request in flight for the
daemon, as in PDD001 "When the Daemon Is Idle". So a daemon in exit-when-idle
mode does not exit while a client talks to a worker. A worker that is awake only
for `sync` does not hold the daemon alive, as PDD006 says of sync. When the
daemon stops, it calls `shutdown` on each worker first, as part of PDD001
"Stopping".

### Limits and Crashes

Each worker runs with a memory ceiling, a CPU weight lower than that of the
daemon, and a CPU deadline for each turn of its guest kernel. A worker that
reaches its ceiling or a deadline is killed. No worker can starve the daemon of
CPU, and no guest kernel can hold a core forever.

- The memory ceiling is `SAPLING_WORKER_MEMORY`, 1 GiB by default. The embedder
  bounds the linear memory of the guest kernel at the ceiling minus 256 MiB,
  which it keeps for itself and the compiler. A guest kernel that grows past
  that bound traps, and the worker exits. On Linux, the daemon also sets
  `RLIMIT_DATA` of the worker to the whole ceiling before `exec`. A worker past
  it fails to allocate and aborts. macOS does not enforce `RLIMIT_DATA` on
  mappings, so there the bound of the embedder is the only ceiling.
- `RLIMIT_DATA` counts only private memory. So the sandbox of a worker on Linux
  allows no shared memory: `mmap` makes only a private mapping, `memfd_create`
  fails as a call that the kernel lacks, and no segment of System V shared
  memory can be made. Native code that escapes Wasm cannot pass the ceiling with
  a shared mapping. Wasmtime makes a memory file for the image of the linear
  memory of a module. Without one, it copies the image into the linear memory,
  which is private memory, and the ceiling counts it.
- The sockets of clients that the daemon hands to a worker, and their kernel
  buffers, are outside `RLIMIT_DATA`. A guest kernel that never answers keeps
  each socket that it gets. So the daemon hands one worker at most 256
  connections of clients at once, and the worker tells the daemon when each one
  closes. An open past that count fails with the code `WORKER_FULL`, and asks
  the client to close a connection first.
- A client speaks HTTP/1.1 or HTTP/2 on the socket of an open. The worker tells
  them apart by the preface of HTTP/2. The state of a stream of HTTP/2 is in the
  memory of the worker. So a worker takes at most 256 streams at once on one
  connection, and at most 2048 on all its connections together. It refuses a
  stream past either bound with `REFUSED_STREAM`. The daemon also sets
  `RLIMIT_NOFILE` of the worker to 384 before `exec`, on each platform, in place
  of the higher limit of the daemon. So a worker cannot hold more descriptors
  than that. A compile process gets the same limit.
- The CPU weight is the nice value `SAPLING_WORKER_NICE`, 19 by default, against
  0 for the daemon. On macOS, the worker also takes the background band of the
  task policy, `PRIO_DARWIN_BG`.
- A worker that the daemon starts for a client, at an `open`, keeps the nice
  value of the daemon, and takes no background band: a person waits for it. The
  daemon picks the value as it starts the worker, and does not change it later.
  A process with no privilege can raise its nice value, but it cannot lower it:
  on Linux that needs `CAP_SYS_NICE` or room in `RLIMIT_NICE`, which is 0 by
  default, and on macOS it needs root. So a worker that starts for `sync` keeps
  nice 19 when a client opens it later, until it stops. Its CPU deadline still
  bounds each turn of a worker that runs at the nice value of the daemon.
- The CPU deadline applies to one turn of the guest kernel. A turn starts when
  the embedder runs the store of the guest kernel. It ends when each task of the
  guest kernel waits: for the host, for a stream, or for the clock. A guest
  kernel that uses more CPU time than the deadline in one turn traps, and the
  worker exits. The deadline is for a turn, not for a call. So a request that
  waits, or a stream of a subscription that stays open with nothing to send,
  never reaches it.
- The deadline of a turn is the largest of those of the calls in progress:
  `SAPLING_WORKER_INIT_DEADLINE` while `init` runs, 10 seconds by default;
  `SAPLING_WORKER_SYNC_DEADLINE` while a `sync` runs, 10 seconds by default; and
  `SAPLING_WORKER_HANDLE_DEADLINE` at all other times, 10 seconds by default.
  Each value is in milliseconds, or has the suffix `ms` or `s`. While `shutdown`
  runs, no deadline applies, because the daemon kills a worker that does not
  exit by the deadline of its shutdown.
- A compile process runs with the memory ceiling and the CPU weight of a worker.
  Its deadline is `SAPLING_WORKER_COMPILE_DEADLINE`, 150 seconds by default, in
  the time of the clock on the wall, from its start to its exit. The daemon
  kills a compile process that has not exited by then, with its child in the
  sandbox. The start of its worker fails with an error that names the deadline.
  Other keys do not wait for it. The daemon keeps at most 4 KiB of the standard
  error of a compile process as the reason of a failure, and logs at most 64
  lines of it. It reads the rest, and drops it.

The embedder runs Wasmtime with epoch interruption. A thread adds one to the
epoch each 50 milliseconds. At each tick, while Wasm runs, the embedder reads
the CPU time of its thread, and traps a turn that is past its deadline. So a
guest kernel traps at most about one tick after its deadline. The deadline
counts CPU time, not the time of the clock on the wall. Under load, a worker at
nice 19 can wait a long time for a core, and that is not the fault of its guest
kernel. A task of the guest kernel that spins after its call ended traps too,
and its worker exits. The instantiation of the component runs its start
functions. It is part of the boot, so each of its turns has the deadline of
`init`. If the embedder cannot read the CPU time of its thread, the turn traps,
because the deadline cannot hold. On Linux and macOS that read does not fail, so
a failure is a fault of the embedder, for example a filter of the sandbox, and
the first turn shows it.

The defaults come from a measurement of each turn in the device, persona, and
space domains, through the whole test suite, with parallel load on 28 cores. The
daemon and the worker are a debug build there, and each guest kernel is built
for release (`opt-level = "s"`, with LTO), as the build of the components always
builds it. The longest turn of `init` used 226 ms of CPU. The longest turn while
a `sync` ran used 139 ms. The longest of each other turn used 1,545 ms, and
99.9% of the turns over 5 ms used less than 1,389 ms. Most of that time is in
the guest kernel, as it serves a write. The deadline of such a turn is more than
3 times the longest. `init` and `sync` get more room, more than 36 times the
longest turn of their kind. A large space can need more work at boot and at a
sync than the test suite shows.

The default deadline of a compile process comes from each compile of the
components of the device, persona, and space domains, at a time when each domain
had a component of its own, and of each test guest kernel, through the whole
test suite, in a debug build that runs with full parallel load and an empty
cache. The longest compile took 7.6 seconds. 150 seconds is about 20 times that,
and leaves room for a slower machine and a larger guest kernel.

A turn is not a whole call. A guest kernel that waits for a short time in each
turn of a loop, and never ends its call, does not reach a deadline. It uses CPU
at the lowest weight only, and the idle rule does not stop its worker while the
call is in progress.

The daemon uses no cgroup. The rule of "no internal processes" of cgroup v2
forces the daemon into a leaf cgroup of its own first. A daemon that a person
starts in a terminal, or a test, often has no delegated cgroup at all. So no
kernel kills a worker for its memory. The trap or the failed allocation ends it.
The daemon uses no `RLIMIT_AS`, because Wasmtime reserves many GiB of address
space for each linear memory. The defaults come from a debug worker that runs
the test guest kernel: about 95 MiB of data and 100 MiB resident.

One gap stays. The kernel keeps the bytes that wait in the buffer of a pipe or
of a socket, and `RLIMIT_DATA` does not count them. Native code that escapes
Wasm can make pairs of Unix sockets and pipes, and fill each buffer. The number
of descriptors of the worker bounds this memory, and so does the default size of
a buffer, which the sandbox does not let the worker change. Only the memory
controller of a cgroup counts it, and this design puts no worker in a cgroup of
its own.

When a worker process exits with no `shutdown`, the daemon does these steps:

1. It closes each socket that it handed over to a client for that worker. The
   client reads the end of the stream.
2. It starts a new worker at the next `open` or `sync`.

If the worker of (P, S) crashes too often in a short time, the daemon marks (P,
S) as failing in the index layer of P. The daemon then starts no worker for (P,
S), for `sync` or for `open`. An `open` gets an error that says that the space
is failing. `sapling status` and the persona domain show the state. The person
can retry, with `sapling space retry`, and a retry clears the mark. So a space
whose guest kernel is broken does not use CPU in the background forever.

The daemon does not try a failing space again on its own. A head that a peer
offers for a failing space calls `sync` once, and the daemon starts no worker
for it. The daemon keeps the latest change of each cell of each peer of the
space, and a retry by the person calls `sync` with them. The daemon forgets a
crash after the time in which the crashes count, and the crashes of a space go
when the daemon marks it.

The daemon does not retry a request for a client. A request in flight when a
worker crashes fails, and the client decides what to do, as with a stream in
PDD003.

## The Sandbox of a Worker

Each worker runs as the same OS user as the daemon. The data directory holds
keys that this user can read. PDD002 and PDD004 say that "a process that can
read the data directory can act as each persona on this device". Code can escape
the Wasm sandbox into the native code of a worker. If that process can read
files, that code can read every key. The process boundary alone gives isolation
of faults, but not of keys.

So the OS sandbox is mandatory. A worker reaches nothing but these:

- its socket to the daemon,
- the sockets that the daemon hands to it for clients,
- the compiled artifacts that it maps, read only,
- the files of the stores of its stack that the daemon hands to it, read only.

The compile process gets the bytes of one component and the file for one
artifact, and nothing else.

Custody of keys will take the most sensitive keys off the disk. The sandbox
still matters then. A worker that escapes can try the daemon next. So the
guarantee names these as well:

- A worker cannot trace another process (`ptrace`), and cannot read the memory
  of another process through `/proc`. The daemon marks itself as not dumpable.
  With the classic setting of Yama, a process can attach to any process of the
  same user that is dumpable ([Yama]).
- A worker cannot reach the session bus of D-Bus. So it cannot ask the Secret
  Service for a key.
- A worker cannot open a network socket, and cannot open a file by path.

If the daemon cannot apply the sandbox, it does not start the worker. The person
sees an error that names the missing feature of the kernel. Sapling runs no
content without its sandbox.

### Linux

The daemon applies the sandbox when it starts the worker:

- new namespaces for the user, the mounts, the network, and the process IDs,
  with an empty root and no network device,
- Landlock rules that allow no access to the file system ([Landlock]),
- a seccomp filter that allows only the system calls that the embedder needs,
  and no shared memory ([seccomp]),
- `PR_SET_NO_NEW_PRIVS`, and no capabilities.

Chrome sandboxes its renderers on Linux with namespaces and seccomp-bpf ([Chrome
Linux sandbox]).

### macOS

The daemon applies a Seatbelt profile, by the `sandbox(7)` API, to each worker
after it starts. The profile denies by default. It allows no file access by
path, no network, and no lookup of Mach services except those the embedder
needs. Chrome sandboxes its renderers on macOS in this way: its policies are "a
series of rules that either allow or deny access to specific resources",
compiled and applied to each new process ([Chrome macOS sandbox]). This is not
the App Sandbox of the Mac App Store.

Wasmtime compiles to machine code at run time. Under the hardened runtime of
macOS, this needs the entitlement that allows code made at run time ([Apple JIT
entitlement]). Only the compile process and the workers need it, not the daemon.

## Clients

### Open

A client reaches a worker on a socket that the daemon hands over. The daemon is
not on the data path after that.

```text
client                              daemon                              worker
──────                              ──────                              ──────
POST /api/sapling/open
  { "domain": "space",
    "persona": "did:key:…2doK",
    "subject": "did:key:…bTQ2" }
  Authorization: UCAN <chain>   ──▶ make sure that the chain reaches the domain
                                    find the worker, or start it
                                    make a pair of connected sockets: a, b
                                    send b to the worker  ─────────────────▶ accept b
◀── 101 Switching Protocols
◀── one message, SCM_RIGHTS(a)
    the connection closes
HTTP on a  ────────────────────────────────────────────────────────────────▶ handler
```

A process passes an open file descriptor to another process over a Unix socket
with an `SCM_RIGHTS` message ([unix(7)]). An HTTP response cannot carry one. So
`open` upgrades the connection, as a WebSocket handshake does. Then it sends one
message with the descriptor, and closes.

An `open` is the live request that the daemon judges, once, when it hands over
the socket. The invocation of the open names its access: `/use/get` to read, or
`/use` to read and write, which the grant must give. The device domain is the
one exception: only the daemon writes the device index layer, so a grant over it
gives `/use/get` alone. An open can also be of the ability of a named command of
PDD005, `/use/put/sapling/name` or `/use/put/sapling/petname`. Its connection
runs those commands alone, and reads nothing. So a named command still needs
only its ability. The authority of the connection lasts until the earliest
expiry of the delegations of its proof, as the authority of a subscription does
in PDD003, "Authority › Expiry". The daemon hands the worker the access and the
expiry with the socket. The worker gives both to the guest kernel in the headers
`sapling-access` and `sapling-expires` of each request, in place of any that the
client sent. It answers a request that arrives after the expiry with `403`
`OPEN_EXPIRED`, and closes the connection 1 second after the expiry, so a stream
that the guest kernel still writes then ends. A subscription sends `expired` at
the expiry. A client that wants a fresh judgement opens again.

The test in `open` is the same as the test of PDD003 "The Check", with the
domain in place of the space. A chain for the device domain is rooted in the
system of the storage. The check has a step that refuses a chain whose first
link the subject did not issue. After that step, the check refuses with `403`
each proof that holds a link with the mark of a session link. For that mark, see
[The Session Key of a Worker](#the-session-key-of-a-worker). The check of each
route of the daemon socket does the same. The test is no stronger than the mode
of the socket, because the grant route has no other authority. With `open`, the
daemon has one gate for every client: the mode of the socket.

A list creates no persona and no space, as PDD002 says. A worker needs three
things to boot: the device index layer, its registry key, and the artifact of
the built-in guest kernel. The artifact is in the cache of compiled components.
So an open of the device domain makes each of them that is not there yet.

### The CLI

The CLI and the frame can receive a descriptor, because they are Sapling code. A
general HTTP client cannot. `curl --unix-socket` connects to a path. It cannot
take over a descriptor from another exchange. So an agent with `curl` reaches
each route of the daemon socket, as PDD001 "The Wire" says, but not the routes
of a domain. Agents use the CLI. The CLI already covers what an agent needs from
a space: `fact query`, `fact assert`, `fact subscribe`, and the named commands.

A command of the CLI that names a persona or a space by name resolves the name
first, in the domain that holds it. The daemon resolves no selector:

```text
sapling fact query -p Ana -s "Book club" q.json
  1. grant over the device index layer          (daemon)
  2. open the device domain; resolve "Ana"       → P
  3. grant over the persona space of P          (daemon)
  4. open the persona domain of P; resolve "Book club" → S
  5. grant over S                               (daemon)
  6. open the space domain of (P, S); POST the query
```

Each step that opens a domain can start its worker. So without more, one query
of a named space can make three cold starts. The CLI keeps the results of steps
1 to 4 for the life of the command. For `fact query`, `fact subscribe`,
`fact transact`, `fact assert`, and `fact retract`, it also keeps them between
commands, in the file `selectors.json` of the runtime directory:

- The answer of a grant has `names`, a mark of the state that a selector
  resolves against. `names.device` is a mark of the head of the device index
  layer. `names.persona`, for a grant as a persona, is a mark of the heads of
  the index layer of the persona and of its persona space. A mark is the BLAKE3
  hash of the versions of the cells of those heads. The daemon reads no tree and
  no name for it.
- The CLI keeps each DID that a selector resolved to with the mark of the grant
  of its step: `names.device` of step 1 for a persona selector, and
  `names.persona` of step 3 for a space selector.
- A later command asks for the grant of step 5 with the kept DIDs. If the grant
  gives the same marks, the command opens the space domain, and so starts one
  worker at most. If a mark is not the same, or the grant or the open is
  refused, the CLI drops what it keeps and does steps 1 to 6.

A change of a name, of a petname, or of the list of spaces moves a head, and so
changes a mark. So a kept selector never resolves to a DID that a new resolve
does not give. The file keeps at most 64 selectors, each for at most one day,
and only those of the build that wrote them. A file that cannot be read or
written keeps nothing.

The persona domain lists the spaces of its persona. `sapling space list` joins
the lists of every persona of the device, and gives each space its suffix among
them. So `-p` does not change a suffix, as PDD005 "Lists" says.

The person sees the same commands and the same output as in PDD002 to PDD006.

`sapling persona create` opens the device domain and calls its route.
`sapling space create`, `member add`, and `space join` open the persona domain
and call its routes. So a window and the CLI take the same path to each effect.

### The Routes of the Daemon

The daemon socket serves these routes:

- `GET /api/sapling/status`, `POST /api/sapling/echo`, and
  `GET /api/sapling/lease`, from PDD001.
- `POST /api/sapling/grant`, from PDD003. It takes DIDs, not selectors, because
  the daemon reads no names. Its subject is the device index layer, a persona
  space, or a space. Its answer also has `names`, the marks of
  [The CLI](#the-cli).
- `POST /api/sapling/open`, from this design. It is a vendor route, as in PDD001
  "Vendor Routes".
- `GET /api/sapling/repository/{S}/peers?peer=<did>…`, from PDD006 "Peers": the
  state of the device peers of S. It is what the daemon knows of the network,
  and it reads no tree.

A debug build also serves `POST /api/sapling/test/…` routes for the tests, such
as `test/index`, which answers what the index layer of a persona holds for the
network. A release build has none.

A guest kernel serves every other route of PDD002 to PDD006. The persona and
space routes of PDD002 are routes of the device and persona domains. The query,
subscribe, keys, and transact routes of PDD003 are routes of the space domain,
with their paths and their meaning. The named commands of PDD005 and PDD006 are
routes of the persona and space domains. A request for such a route on the
daemon socket gets a 404 with `not_found`, as PDD001 "Vendor Routes" says.

## The Cost of a Start

A worker that is not awake starts cold: the daemon starts its process, and the
worker loads its guest kernel and calls `init`. Six things make this cheap.

- The daemon checks and hashes the built-in guest kernel once, and does not copy
  it. See [The Cache of Compiled Components](#the-cache-of-compiled-components).
- The worker maps its artifact read only, and does not read it into memory.
- One guest kernel serves each domain, so the workers of every domain that run
  it map one artifact and share its pages. A start of a domain that did not run
  yet finds the artifact compiled.
- The worker loads its artifact while the daemon derives its session key and
  signs its chain. The daemon reads the chain from the space to the device peer
  of the persona while the process of the worker starts.
- The grace time adapts. See [When a Worker Stops](#when-a-worker-stops).
- The CLI keeps the selectors that it resolved, while the state that they
  resolved against is the same. So a query of a named space starts at most one
  worker, the space domain. See [The CLI](#the-cli).

Two benchmarks measure the cost. Each is a test that the suite ignores, and that
prints what it measured: `it_measures_the_cost_of_the_start_of_a_worker` and
`it_measures_the_cost_of_a_query_with_the_cli`, of `tests/worker.rs`. These are
the median times, of 10, of a debug build on one machine, without and with these
six things. The first query is one query in each of three runs:

| Benchmark                                                        | Without                   | With                                |
| ---------------------------------------------------------------- | ------------------------- | ----------------------------------- |
| A start of a worker of the space domain, artifact in the cache   | 84 ms (79 ms to 107 ms)   | 50 ms (44 ms to 54 ms)              |
| A query with the CLI, no worker awake, the first                 | 305 ms, 3 workers started | 215 ms to 252 ms, 3 workers started |
| A query with the CLI, no worker awake, selectors resolved before | 305 ms, 3 workers started | 109 ms, 1 worker started            |
| The same query at once again, its workers awake                  | 114 ms, no worker started | 65 ms, no worker started            |

Without them, a start spends about 6 ms in the daemon to check, hash, and copy
the component. It also spends about 26 ms in the worker to read the artifact of
21 MB and copy it again into the engine. With them, the daemon spends less than
0.1 ms. The worker reads its boot about 10 ms after the start of its process.
Most of the rest is the session key, its chain, and `init`. A query whose
workers are awake gets faster too: with the selectors that it kept, it sends no
request to the device domain and the persona domain.

## The Cache of Compiled Components

Wasmtime compiles a component to machine code. Every domain, and many spaces,
share one version of a guest kernel, so the daemon keeps a cache of compiled
artifacts. Each artifact is keyed by the hash of the component, the version of
the engine, and the settings of the engine.

The workers map artifacts, read only. A worker never writes the cache.

A worker gets its artifact as one descriptor, open read only. It maps the file
private and read only, and reads no copy of it. On Linux, Wasmtime runs the code
from that mapping (`Component::deserialize_raw`): the pages of the machine code
turn read and execute, and each other page stays read only. So the workers of
one artifact share its pages in the page cache, and no page of the artifact is
ever writable. `RLIMIT_DATA` counts only a private mapping that is writable, so
the artifact does not count against the memory ceiling. The ceiling stays for
what the guest kernel and the embedder grow, and the size of an artifact is the
size of a file that only a compile process writes. A file on a file system that
is mounted `noexec` cannot turn executable. Then, and on macOS, where each page
of a file that turns executable must be signed, Wasmtime copies the mapping once
into memory of its own. Wasmtime opens a file by its path for
`Component::deserialize_file`, and a worker can open no file by its path, so the
worker maps the descriptor itself.

The daemon checks the built-in guest kernel against the world, and hashes it,
once. It keeps the key. Those bytes are part of the executable, and they do not
change while the daemon runs. It checks and hashes the bytes of any other
component at each start. It opens the artifact by its key at each start.
Wasmtime warns that an artifact from an untrusted source "can trivially be used
to execute arbitrary code" ([Wasmtime deserialize]). Suppose that a worker can
write the cache. Then a compromised worker can put its own machine code under
the hash of a popular guest kernel. Each worker of each persona that maps it
then runs that code.

So only a compile process writes the cache:

1. The daemon gets the bytes of a component by its hash, and makes sure of the
   hash.
2. The daemon starts a compile process in its sandbox, with those bytes and one
   file for the artifact.
3. The compile process compiles that one component, writes the artifact, and
   exits. The daemon kills a compile process that does not exit by its deadline,
   as [Limits and Crashes](#limits-and-crashes) says.
4. The daemon moves the artifact into the cache.

To poison the artifact of H, an attacker must exploit the compiler with the
bytes of H. So the only code that an attacker can poison is its own.

A private mapping shows a later write to the file in each page that the worker
did not copy. On Linux, the worker copies no page, so a write to the artifact
changes the code of each worker that runs it. The daemon does not hash the
artifact before it gives the descriptor to a worker, and the worker does not
seal a copy. This is acceptable:

- The cache is a directory with mode `0700`, and each artifact has mode `0444`.
  Only the user of the daemon, or root, can write an artifact. That user owns
  the daemon, its data, and its keys, so a write to an artifact gives them
  nothing that they do not have.
- A hash before each start does not close the gap: the file can change after the
  check, while the worker runs. Only a sealed copy closes it, and a copy is the
  cost that the mapping removes. It took about 26 ms of a start of 84 ms.
- A hash of an artifact of 21 MB costs some milliseconds of CPU in the daemon at
  each start. With the mapping, the daemon spends less than 0.1 ms.

A debug build takes an artifact from the directory that `SAPLING_TEST_ARTIFACTS`
names, with no check, so that the test suite compiles each component once. A
release build must not do this. So no release has debug assertions: the build
script of `sapling` refuses a release build with them, and a check of the flake
finds no variable of the tests in the release binary.

## Where Sapling Differs from Tonk

- Tonk runs one service worker that serves every space of a profile. Tonk plans
  one worker for each space, with a peer of its own that holds a delegation for
  that space only (Irakli, in conversation, 2026-09-30). Sapling has one worker
  for each persona and space, so that two personas never share a process.
- Tonk joins its profile and its spaces by delegations and forwarded commands,
  as Sapling joins its domains through the daemon. Neither puts a profile and
  its spaces in one stack. See
  [Why the Domains Are Not One Stack](#why-the-domains-are-not-one-stack).
- In Tonk, one operator holds `Subject::any()` for the profile ([Tonk
  containment]). In Sapling, each worker holds a session over one subject.
- In Tonk at commit `c573acb8`, a device mints a delegation of 12 hours to a new
  session key at each start ([Tonk session]). In Sapling, the daemon derives the
  session key from the subject root and the guest kernel. So a restart reuses
  one origin of Dialog DB, and a head carries no watermark for an earlier
  session of the same guest kernel. The key changes at an adoption, so that each
  revision names its guest kernel.

## Ground Truth

These facts bound the design. Each has a source in [References](#references).
The Sapling sources are at commit `c7ef0932`. The Tonk sources are at commit
`b41c33e3`. The Wasmtime documentation is of version 49.0.2.

- Chrome on Linux execs a zygote early in the browser process, and forks each
  renderer from it.
- Chrome sandboxes renderers on Linux with namespaces and seccomp-bpf, and on
  macOS with Seatbelt policies that deny by default.
- Yama, at `ptrace_scope` 0, lets a process attach to any process of the same
  user that is dumpable.
- A Unix socket carries an open file descriptor in an `SCM_RIGHTS` message.
- Landlock lets a process without privilege restrict its own access to the file
  system.
- `Module::deserialize` of Wasmtime is unsafe. Input from an untrusted source
  can run arbitrary code.
- In PDD002 and PDD004, a process that can read the data directory can act as
  each persona on the device.
- PDD001 says that an agent with `curl --unix-socket` can reach each route of
  PDD001.
- In the Sapling sources, `dialog.rs` is "the only code of the daemon that names
  the identity and storage APIs of Dialog DB". In the same sources, `wire.rs`
  serves the Tonk routes through axum.
- Dialog DB derives the session key of a peer from the key of the peer, for a
  context ([Dialog DB derived session]).
- The context of a head of Dialog DB holds one watermark for each origin that
  its history ever included ([Dialog DB context watermarks]).

## Test Cases

In each test, the daemon has a new `SAPLING_RUNTIME_DIR` and a new data
directory, unless the test says otherwise. "A test guest kernel" is a component
that the test builds for the world, in place of the guest kernel. The test
controls its behavior. The tests run on Linux, and the tests of the sandbox also
run on macOS.

### The daemon reads no tree of a space

Run the tests of PDD002 to PDD006 with the daemon in a mode that logs each
repository that its Dialog DB opens. The test is acceptable when the log names
only index layers and peer states, and no space or persona space.

With `SAPLING_LOG_REPOSITORIES` set, the daemon logs `opened a repository` for
each branch that it opens, with its repository and its kind: `device index`,
`index layer`, `device peer`, a peer state, or `tree`, a space or a persona
space. The daemon also reads cells of a store directly, to compare their bytes
or to forward them to a worker. It does not log these reads. With
`SAPLING_TEST_LOG_REPOSITORIES` naming a file, the test harness starts each
daemon in that mode and adds each `tree` line of its log to the file, so a run
of the suite leaves the file empty, or absent, when the daemon reads no tree.
The script `no-tree.sh` runs the suite with the file set, and fails if the file
is not empty. The `tests` check of `nix flake check` runs the suite under it.

A lint makes sure that the daemon decodes no cell that it reads directly, but
the head of a branch. The head is the small signed record in the cell `revision`
of a branch. It names the root of a tree, but holds no part of one. The daemon
decodes it in one module, and nowhere else. The file `rust/sapling/clippy.toml`
configures clippy for all code of the crate `sapling`, its tests too:

- `disallowed-types` refuses each name of the revision of Dialog DB (the type of
  the head) and of its tree reference, by any path or alias, outside the module
  that decodes heads. It refuses each name of the revision record everywhere. It
  also refuses the `StreamDeserializer` of `serde_ipld_dagcbor`.
- `disallowed-methods` refuses each call of these decoders of DAG-CBOR:
  `from_slice`, `from_reader`, `from_reader_once`, `iter_from_reader`,
  `Deserializer::from_slice`, and `Deserializer::from_reader` of
  `serde_ipld_dagcbor`, `Codec::decode` and `Codec::decode_from_slice` of
  `ipld_core`, which `DagCborCodec` implements, `Encoder::decode` of
  `dialog_storage`, and `wire::decode` of `dialog_peer_iroh`.
- A call that decodes other DAG-CBOR, such as a message of the link to a worker,
  a frame of a watch, or a head in the module that decodes heads, has an
  `#[expect(clippy::disallowed_methods)]` with a reason. A review of each such
  call is necessary.

The `clippy` check of `nix flake check` fails on each other name or call. The
lint does not see a decoder that the configuration does not name, or a decode in
another crate that the daemon calls. A test makes sure that the configuration
names each of these items.

### The device index

Create two personas and a space for each. Restart the daemon. The test is
acceptable when:

- `sapling persona list` and `sapling space list` show the same personas and
  spaces as before the restart.
- No index layer holds key material of any kind: no signing key of the key
  store, no persona key, sealed or not, and no block of a peer state, so no
  sealed space key, no delegation from P to its device peer, and no space
  record. Each index layer of a persona has the branch `main` alone. No index
  layer holds a reference to a key.
- The data directory holds the entries of
  [The Layout of the Data Directory](#the-layout-of-the-data-directory), for the
  two personas and their spaces, and nothing else.

### The daemon holds the session key

Open a space domain. The test is acceptable when:

- The chain from `session.proofs()` goes from the device peer of the persona to
  the session key, over the space, with an expiry.
- No file in the data directory or the runtime directory holds the session key.
- The test dumps the memory of the worker process, searches it for the session
  key, and finds no match.
- After the expiry passes, the guest kernel gets a renewed chain, and its
  handles still work: it still reads and writes its space.
- A signature over a head or a revision record is over bytes that start with a
  domain tag of Dialog DB. The session key signs no UCAN delegation for the
  guest kernel.
- An invocation that a session key signs, over its chain, gets `403` on the
  daemon socket.
- After a restart of the worker, the session key has the same DID. After an
  adoption of a test guest kernel, it has a new DID.
- While a worker of a key stops, an open of the same key starts no second worker
  until the first process ends.

### Open hands over a socket

Run `sapling fact query` against a space. The test is acceptable when:

- The query gives the same result as in PDD003 "Assert and query a fact".
- The daemon log shows one `open` and no bytes of the query.
- A query with a chain that does not reach the space gets a 403 from `open`, and
  no worker starts.

### A route of a space on the daemon socket

Send `POST /api/repository/{space}/branch/main/query` to the daemon socket with
`curl --unix-socket`. The test is acceptable when the answer is a 404 with
`not_found`.

### A worker stops when idle

Open a space domain with `sapling fact subscribe`. The test is acceptable when
the worker runs while the subscription is open, and stops after the grace time
once it closes. A daemon in exit-when-idle mode does not exit while the
subscription is open.

### A crash loop

Install a test guest kernel whose `init` traps. Run `open` until the daemon
marks the space as failing. The test is acceptable when:

- `open` gets an error that names the failing state.
- `sapling status` shows the space as failing.
- A `sync` for the space starts no worker.
- After a retry by the person and a fix of the guest kernel, `open` works.

### Limits

A test guest kernel allocates memory with no end. The test is acceptable when
the daemon kills the worker at its ceiling, the daemon still answers `status`
within 1 second throughout, and the other workers keep running. A test guest
kernel that spins on the CPU does not delay `status` by more than 100
milliseconds.

A test guest kernel spins on the CPU in `init`, in a request, and in `sync`. The
test is acceptable when the worker ends at the CPU deadline of its turn each
time, and the daemon records a crash. A guest kernel that spins in `init` at
each start marks its space as failing after the count of crashes. A request that
waits for longer than the deadline, and a stream that stays open, do not trap.

A head that a peer offers for a failing space calls `sync` once, and a retry by
the person calls `sync` with it again.

### The sandbox

A test guest kernel that escapes Wasm is out of reach for a test. So these tests
run a native probe in the worker mode, in the sandbox of a worker. The test is
acceptable when, on Linux and on macOS:

- The probe cannot open a file in the data directory, or any file by path.
- The probe cannot open a TCP or UDP socket.
- The probe cannot attach to the daemon with `ptrace`, or read
  `/proc/<daemon>/mem`.
- The probe cannot connect to the session bus of D-Bus.
- On Linux, the probe cannot map private memory past the memory ceiling, map
  shared memory, make a file in memory, or make a segment of shared memory.
- On a kernel without the features that the sandbox needs, the daemon starts no
  worker, and `open` gets an error that names the missing feature.

### No inherited memory

Load a persona key in the daemon. Start a worker. The test is acceptable when a
scan of the memory of the worker process does not find the bytes of the persona
key, of the device peer key, or of the registry key.

### The cache of compiled components

Open two spaces whose guest kernels have the same hash. The test is acceptable
when:

- One compile process runs, and both workers map the same artifact.
- Each worker maps the artifact read only, and runs its code from the mapping:
  no mapping of the artifact is writable, and one is executable.
- A worker cannot write to the cache.
- A change to the engine settings gives a new artifact, with a new key.
- A compile process that hangs is killed at its deadline, with its child in the
  sandbox, and the start of its worker fails with an error that names the
  deadline. A worker of another key starts while it hangs.

### The cost of a start

The test is acceptable when:

- A query with the CLI of a named space whose selectors resolved before, with no
  worker awake, starts one worker.
- Once a new space has the same name, the same query resolves its selectors
  again, and the CLI refuses the selector that now matches two spaces.
- A worker that a client opens runs at the nice value of the daemon.
- The grace time of a key doubles at each start soon after a stop, up to 60
  seconds, and is 5 seconds again after a longer pause.

## References

- [Sapling] - the four roles, the five specifications, and the Rule of 2.
- [CLI and Daemon Foundation] - the binary, the wire, leases, and idle.
- [Personas and Spaces] - the device index, sessions, and selectors.
- [Queries and Transactions] - the routes, the check, and grants.
- [Personas as Repositories] - the persona as a repository, and where keys live.
- [Names and Petnames] - names, petnames, and named commands.
- [Sharing and Direct Sync] - share, join, the responder, the check of a
  revision, and sync.
- [Site Isolation] - one renderer for each site.
- [Chrome zygote] - the zygote is execed early, and renderers are forked from
  it.
- [Chrome Linux sandbox] - namespaces and seccomp-bpf for renderers.
- [Chrome macOS sandbox] - Seatbelt policies for renderers.
- [Dialog DB derived session] - a session key derived from the key of a peer.
- [Dialog DB context watermarks] - one watermark for each origin in the context
  of a head.
- [Tonk session] - a delegation of 12 hours to a new session key.
- [Chrome WebUI] - privileged pages that run in renderers with extra bindings.
- [Yama] - the settings of `ptrace_scope`.
- [unix(7)] - `SCM_RIGHTS`.
- [Landlock] - access control of the file system for a process without
  privilege.
- [seccomp] - filters on system calls.
- [Apple JIT entitlement] - code made at run time under the hardened runtime.
- [Wasm Components] - the Component Model and WIT.
- [Wasmtime deserialize] - why a compiled artifact must come from a trusted
  source.
- [Tonk name mirror] - the mirror of a space name on the profile branch, at
  commit `b41c33e3`.
- [Tonk containment] - a vocabulary for each origin, and the operator, at commit
  `b41c33e3`.
- [Sapling sources] - the daemon, at commit `c7ef0932`.

[Sapling]: ./PDD000%20Sapling.md
[CLI and Daemon Foundation]: ./PDD001%20CLI%20and%20Daemon%20Foundation.md
[Personas and Spaces]: ./PDD002%20Personas%20and%20Spaces.md
[Queries and Transactions]: ./PDD003%20Queries%20and%20Transactions.md
[Personas as Repositories]: ./PDD004%20Personas%20as%20Repositories.md
[Names and Petnames]: ./PDD005%20Names%20and%20Petnames.md
[Sharing and Direct Sync]: ./PDD006%20Sharing%20and%20Direct%20Sync.md
[Site Isolation]:
  https://www.chromium.org/Home/chromium-security/site-isolation/
[Chrome zygote]:
  https://chromium.googlesource.com/chromium/src/+/main/docs/linux/zygote.md
[Chrome Linux sandbox]:
  https://chromium.googlesource.com/chromium/src/+/main/docs/linux/sandboxing.md
[Chrome macOS sandbox]:
  https://chromium.googlesource.com/chromium/src/+/main/sandbox/mac/README.md
[Chrome WebUI]:
  https://chromium.googlesource.com/chromium/src/+/main/docs/webui/webui_explainer.md
[Yama]: https://docs.kernel.org/admin-guide/LSM/Yama.html
[unix(7)]: https://man7.org/linux/man-pages/man7/unix.7.html
[Landlock]: https://docs.kernel.org/userspace-api/landlock.html
[seccomp]: https://man7.org/linux/man-pages/man2/seccomp.2.html
[Apple JIT entitlement]:
  https://developer.apple.com/documentation/bundleresources/entitlements/com.apple.security.cs.allow-jit
[Wasm Components]: https://component-model.bytecodealliance.org/
[Wasmtime deserialize]:
  https://docs.rs/wasmtime/49.0.2/wasmtime/struct.Module.html#method.deserialize
[Tonk name mirror]:
  https://github.com/tonk-labs/tonk/blob/b41c33e3b264497d6dd7c229ba6b70150d9771c8/plan/command-containment.md?plain=1#L28-L35
[Tonk containment]:
  https://github.com/tonk-labs/tonk/blob/b41c33e3b264497d6dd7c229ba6b70150d9771c8/plan/command-containment.md?plain=1#L1-L80
[Sapling sources]:
  https://github.com/dialog-db/sapling/tree/c7ef09326e8c2b69c12f3a547886401203a9d655/rust/sapling/src
[Dialog DB derived session]:
  https://github.com/dialog-db/dialog-db/blob/53209fa0c0904fd56372781aaf9a6df0c5084108/rust/dialog-peer/src/peer/builder.rs#L508-L519
[Dialog DB context watermarks]:
  https://github.com/dialog-db/dialog-db/blob/53209fa0c0904fd56372781aaf9a6df0c5084108/rust/dialog-artifacts/src/history/context.rs#L63-L66
[Tonk session]:
  https://github.com/tonk-labs/tonk/blob/c573acb8b87fd74e4052469008d9406c1b65f3b0/rust/tonk-identity/src/session.rs#L1-L30
