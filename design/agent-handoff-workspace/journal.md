# Journal: agent handoff workspace

## Reflective inquiry

|  | Understanding | Activity |
|---|---|---|
| **Status** | Built: members as workspace data, a session key per member (H2 confirmed: sessions derived after the branch is open commit fine), invite links and agent bearer tokens (hashes only, outside the workspace), version history naming each author, undo per member. Boards are the only canvas; the tldraw drafting table is removed. | Building. Next: serve on Funnel with `--public-url`; then what reading a table returns to an agent, and shipping. |
| **Agenda** | H1 and H3 still open, to be answered in the first two-machine session. Undo restores a value over a later edit by someone else to the same field (no conflict check). Canvas: H11 confirmed (agents place readable notes and mocks on the board in one pass); H12 open (a teammate sorts the triage material on the board without help). | Boards are the canvas. Next: a teammate sorts "Sign-in triage (board)" (H12). |

Earlier status, kept for the record:

|  | Understanding | Activity |
|---|---|---|
| **Status** | Dialog already attributes every revision to the key that signed it, and one server can write through a separate, stable session key per member on one branch (F2 to F4). The server today has one key, no sign-in and one shared undo stack (F1, F6, F8). Jack has decided: link to the live table, teammates on separate machines, no approval step. | Directing. A session per member is proposed in [direction.md](direction.md); not decided until Jack reads it cold. Nothing is built; the half-built Handoffs row is not carried forward. |
| **Agenda** | Does server-held attribution satisfy the test (H1)? Can a session be added to a running server (H2)? Do concurrent table edits lose work that matters (H3)? | Jack's read of the direction. Then, one matrix each: how people sign in; where the server is hosted (with the tldraw licence, F11); where credentials live; what reading a table returns to an agent; the shipment and its statuses; per-member undo; how attribution shows in the UI; logging what an agent reads. |

## 2026-12-08, Directing: identity, the entry point, and the spike

**Asked.** Jack stopped the Ship build to talk through how it should work.
The workspace should have users; "connect an agent" should onboard an agent
so its changes trace to it; a drafting table should be the entry point an
agent is pointed at by link, with nothing copied. Asked whether the link
points at the table as shipped or the live table: live. Whether teammates
join from separate machines now or are simulated on one: separate machines.

**Learned.** Dialog's history already names the actor of every revision:
`Version.origin` derives from the branch and the signing key, and the
revision record keeps the issuer's DID (F2). The server signs everything
with one key (F1), which is why every version reads the same author. The
spike below showed one peer writing through two session keys to one branch
with distinct origins and issuers (F3), and that session keys are stable
per context (F4). So per-member attribution needs no new data, only a
session per member. The keys are the server's (F5), which is H1. Undo is one
shared stack (F6), which breaks as soon as there are two members. The
half-built Ship copied the spec into a database row; with a live link, that
copy is what the design removes. Its reading of a table (spec, then context
by distance, cards resolved) is still what an agent needs, and can be kept.

**Decided.** Link to the live table (O1); separate machines (O2). Proposed,
not decided: a session per member on one hosted server. Not porting to Tonk
is Claude's opinion (O4), open for Jack.

### The spike

Added to `notion-dialog/server/src/store.rs` as a test module, run, and
removed. The core of it:

```rust
let human = peer.session(b"member:human").space(peer.state()).allow(Subject::any()).await?;
let agent = peer.session(b"member:agent").space(peer.state()).allow(Subject::any()).await?;
let repo = peer.space("workspace").open().perform(&human).await?;
let branch = repo.branch("main").open().perform(&human).await?;
branch.transaction().integrate(a_change).commit().publish().perform(&human).await?;
branch.transaction().integrate(b_change).commit().publish().perform(&agent).await?;
// history.select(All), then history.revision_record(version) for each
```

Output:

```
0@BYDpBhAEP8MdReW1KXEhQ14K1fckpyrwFDe1CDWrrJwK urn:notion:a "from human" issuer=did:key:z6Mki8yd… authority=did:key:z6MkmtWM…
1@HjVtsoXe2HUJNbKSiQDHWkQtoRA5GicX6VmWM18mY5K1 urn:notion:b "from agent" issuer=did:key:z6Mkuvwd… authority=did:key:z6MkmtWM…
```

Both sessions read both facts; `member:human` opened twice gave the same DID.

## 2026-12-08, Designing: sign-in and hosting

**Asked.** Jack decided to keep the clone and give it members (O4), and
asked for the sign-in and hosting options.

**Learned.** One credential type, a member token, can serve both a browser
(as a cookie, delivered by an invite link) and an agent (as a bearer header,
which Claude Code sends, F10). Every other sign-in column still needs a
second mechanism for agents. Hosting splits on two things: whether
cloud-hosted agents and teammates without Tailscale can reach the server
(they cannot on a tailnet alone), and whether the workspace has to be up
when Jack's machine is not. The tldraw licence on a public URL is unknown
(H6). Replicas per machine would need sync and merging the clone does not
have, which is out of scope.

**Decided.** Not decided. Proposed in [design-sign-in.md](design-sign-in.md)
and [design-hosting.md](design-hosting.md); Jack decides.

## 2026-12-08, Designing: sign-in and hosting decided; the two checks

**Asked.** Jack chose invite link → member token and Tailscale Funnel, and
asked for the Funnel and tldraw checks before building.

**Learned.** Funnel is allowed on this machine (H7 confirmed). tldraw's
licence check fails on Funnel (H6 refuted): a production build on any HTTPS
hostname other than loopback, with no key, is `unlicensed-production`, the
canvas hides after 5 seconds, and tldraw's CDN is sent the page URL with its
fragment. Plain HTTP passes as development on any host. The check was run
on tldraw's own code offline; serving the workspace on the tailnet to watch
it live was refused by the session's permission check, so the 5-second hide
is read from `LicenseProvider`, not observed. Ngrok and a cloud host hit
the same check, so this is about the canvas, not the hosting choice.

**Decided.** Sign-in and hosting, as Jack chose. Not decided: the canvas
licence. A development build or plain HTTP would sidestep the licence, so
they are not options here. Whether a team test counts as development under
the licence is a reading of its terms (F13), for Jack. Sign-in does not
depend on it and can be built first.

## 2026-12-08, Designing: the canvas, and the licence for this test

**Asked.** Jack: the licence failure is a chance to pick a canvas agents
work in well, since agents should be able to make high-fidelity mocks;
Figma, Paper and Claude artifacts are precedents, Paper and artifacts more
agent-ergonomic than Figma; do any offer an embeddable component library,
or should we build our own? Then: is there a way round the tldraw licence
just for this test?

**Learned.** None of the three can be embedded as an editor: Figma's embeds
are view-only (F14), Paper's agent access runs inside its desktop app
(F17), and artifacts are a pattern, not a library: an HTML document in a
sandbox. The clone already has that pattern, with a small UI kit (F19). The
open-source options are Excalidraw (MIT, F15), which can hand embedded
elements to our own renderer, and Penpot (MPL, F16), which would keep the
design outside the workspace. Keeping the table as workspace data is what
makes a handoff by link and attribution possible, which rules out the
tools that live beside the workspace. tldraw's free 100-day trial key is
the legitimate route for the test (F18). Mocks were deferred earlier the
same day; the two fit if the canvas chosen now does not block mocks later.

**Decided.** Not decided. Open: the question in the agenda, and whether to
take the trial.

**Corrected** (same sitting). Calling a development build "sidestepping the
licence" was wrong: tldraw's docs define development to include any build
with `NODE_ENV` other than `production`, and permit keyless use there
(F20). Whether this test counts is Jack's reading of the licence; the build
is a one-flag change. Patching the check out stays off the table.

## 2026-12-08, Designing: tldraw for the hosted test

**Asked.** Jack asked whether refusing anything short of a trial key was the
position; it was too strict, and was corrected (entry above). He chose the
development-mode build for the hosted test.

**Learned.** `npm run build:test` adds `--define:process.env.NODE_ENV="development"`
to the normal build; the bundle's development check becomes constant true.
Loaded locally in headless Chrome: 12 shapes rendered, no licence gate after
7 seconds, no request to tldraw.com, no licence console errors. Not yet
observed on the Funnel address, which is not served.

**Decided.** tldraw, development build, for this test; resting on Jack's
reading that a hosted internal test is development (F20). The canvas for
mocks stays open (the agenda question).

## 2026-12-08, Designing: what the table is for

**Asked.** Is the drafting table first for making sense of material
together, or a design surface? Jack: sense-making, which is what is tested
now; later it must hold high-fidelity mocks like Figma or Paper.

**Decided.** A whiteboard that can hold HTML frames, not our own HTML board.
tldraw for this test. Building sign-in next.

## 2026-12-08, Building: sign-in, members, attribution, undo per member

**Built.** The server keeps its peer and derives a session per member,
`member:<id>`, on first use; a task-local author set per request picks the
session each commit is made with. Members are `notion.member/*` entities
(name, kind, owner, key, joined, removed). `auth.rs` keeps hashes of invite
codes and tokens in `credentials.json` (mode 600). Every API, events and MCP
request needs the cookie or a bearer token; `/auth/*` handles join, invite,
connect an agent, remove and sign out, for people only. `--public-url` sets
invite links and the accepted origin; first start prints an owner link,
`--sign-in-link NAME` prints a new one. The web client has a signed-out
screen, `/join`, Settings > Members and Connect an agent, and version
history shows each version's member.

**Learned.** `block_history` returned records in tree order, which is commit
order only with one writer; with several, origins interleave and
`page_history` replayed edits out of order (a test failed about half the
time). Sorted by `Version::key_bytes()`, which leads with the edition. The
test now alternates writers so it fails every time without the sort.
Undo was one stack shared by everyone; it is now per member.

**Checked.** 33 tests. Over HTTP: 401 without credentials, invite works once,
cross-origin refused with a valid cookie, an agent's MCP edit attributed to
it, agents cannot manage members, a removed agent's token refused. In
headless Chrome: signed-out screen, join, inviting a person, connecting an
agent, a second person in an isolated context, version history naming Jack,
Eileen and Jack's agent, removal signing the removed person out, a drafting
table saving as its editor.

**Not done.** The paused Ship code is saved outside the repository
(thread storage, `ship-wip/`), with `handoff.rs`'s table reading kept for the
entry point.

## 2026-12-08, Designing: the canvas, revisited

**Asked.** After the stand-up demo on the imported Tonk team workspace,
Jack asked to discuss rolling our own HTML and CSS canvas, akin to Paper.
The morning's decision (design-canvas.md) had said a whiteboard that can
hold HTML frames, not our own board, because every whiteboard interaction
would be ours to build. Asked which interactions the team actually uses.
Jack: FigJam's basics, notes, cards, text, dropping in corpus items
(issues, documents, tables), stamps, sections or groups; and the Paper
side, agents writing high-fidelity mocks (O5).

**Learned.** The backup run (F21): an agent given only the table's link
read every card and reasoned well, but wrote tldraw records directly and
its notes overflowed; tldraw measures text in the browser, so no
server-side writer can size a note. O5 names no arrows and no freehand, so
the cost row that decided the morning is much smaller than it was written.

**Decided.** Reversed, pending the spike: our own HTML board, items as
workspace blocks with position and width (design-canvas.md, "Revisited").
Rests on O5 (an opinion) and on two open hypotheses, H11 and H12; the spike
tests both beside the tldraw table, which stays until it does.

**Backtracked.** From Building to Designing for the canvas only.

## 2026-12-08, Building: the board in the workspace

**Asked.** Jack asked for the board spike to be integrated into the
workspace. Then: does H11 hold on the integrated board?

**Learned.** Boards are now a page layout (`layout: board`), their items
child entities of the page, searchable, with `get_board`, `add_to_board`
and `update_board` over the API and MCP, and stamps named by member. The
backup prompt plus a request for a mock, against a fresh copy of the
Sign-in triage material, confirmed H11 (claims.md): the agent wrote only
through the board's commands, placed everything relatively, and its mock
rendered at a fidelity the tldraw run could not reach. Two frictions: the
3-character minimum on item ids cost one call, and relative placement
honours "no overlap" over "right of", so a tall note beside a short item
lands below whatever it would cover. The agent could not see the rendered
board and said so.

**Decided.** Not yet whether to remove tldraw: that waits on H12, which
needs a teammate, not an agent.

## 2026-12-09, Building: the tldraw drafting table removed

**Decided.** Jack removed the tldraw drafting table: the board does
everything the test needs from a canvas (H11), tldraw cannot run on Funnel
without a licence key (H6), and two canvases split the work. Pages that
were laid out as tables are no longer read as tables. The commits that
built it stay in history.
