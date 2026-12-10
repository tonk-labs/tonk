# A team cannot point its agent at what it worked out, or trace what the agent changed

**Phase: Building.** Direction decided 2026-12-08 (Jack): keep the clone
and give it members. Sign-in, members and per-member undo are built; hosting
on Funnel, reading a table as an agent's entry point, and shipping are next.

## Description

The workshop on 2026-12-08 (Gavin Owens, Eileen Wagner, Jack Douglas) set out
the bet that [notion-dialog](../notion-dialog/handoff-loop-exploration.md)
tests: a team makes sense of its material together in one workspace, hands
the result to an agent, the agent works until it is done, and what it returns
is something the team can act on.

The prototype has the sense-making half: pages, databases, search, and a
tldraw drafting table stored as Dialog data, with version history that
scrubs the canvas live. An agent reaches it through MCP and can put notes and
cards on a table (`add_to_table`). A Ship step was half-built as a
"Handoffs" database row holding a copy of the spec; it is uncommitted and is
not carried forward.

Jack (2026-12-08) asks for three things before shipping is built:

- the workspace should be actually collaborative, with users;
- "connect an agent" should onboard someone's agent into the workspace so
  that its changes can be traced back to that agent;
- a drafting table should be the entry point the agent is pointed at, by a
  link, and the agent queries the rest of the workspace from there, rather
  than being handed copied text.

He has decided that the link points at the **live** table, and that
teammates join from **separate machines**.

What the code does today is in the [claims ledger](agent-handoff-workspace/claims.md).
In short: the server writes everything under one key and has no sign-in, so
every change in history carries the same author; undo is one stack shared by
every client; and the server listens on localhost.

## Problem

A team working out what an agent should do cannot hand that work over
without flattening it, and cannot tell afterwards what the agent did. To
hand it over, someone copies text out of the workspace, which loses the
pointers into the material behind it and freezes it at the moment of
copying. Afterwards, nothing in the workspace says which change was the
agent's, because the workspace knows of one author. Only one person, on one
machine, can take part at all.

**Objectives** (Jack, 2026-12-08): teammates on their own machines work in one
workspace; each person and each connected agent is a member, and every change
traces to the member who made it; an agent is pointed at a drafting table by
link and finds what else it needs from there.

## Approach

Decided 2026-12-08 (Jack), from [direction.md](agent-handoff-workspace/direction.md):
keep the clone and give it members, a session key per member. Implementation
decisions are in `design-*.md` beside this file.

- **One hosted server, one session key per member.** The workspace stays a
  single Dialog repository owned by the server's peer. Each member, human or
  agent, writes through their own session of that peer, so every revision
  in history names that member's key as its issuer, with its own origin.
  The spike on 2026-12-08 showed this working at the pinned dialog revision
  (claims ledger, F1 to F4). The server holds the keys, so the signature
  says "the server attests this member did it", not that the member signed
  it themselves; members holding their own keys is the named later step,
  not this one.
- **Members are workspace data.** A member is an entity with a name, a kind
  (person or agent), for an agent the person who connected it, and the DID
  of its session key, which is how history maps back to a member.
  Credentials (invite codes, tokens) are kept by the server outside the
  workspace, where no member's tools can read them.
- **People join by invite link; agents connect with a token.** "Connect an
  agent" creates the agent's member entity and shows a one-time command to
  add the MCP server with that agent's bearer token. Removing a member
  revokes its token; what it wrote stays attributed.
- **A drafting table is the entry point, live.** The link is the table's
  ordinary URL. Reading a table over MCP returns its spec first and the
  rest of the canvas ordered by distance, with cards resolved to what they
  point at; the agent uses the ordinary tools for anything else. Nothing is
  copied.
- **Ship is a small fact on the table.** Who shipped it, when, to which
  agent, which frame is the spec, and the head of the branch at that
  moment, so "what changed on the table since" and "what the agent changed
  since" are both answerable from history.
- **The return comes out of attribution.** The agent's changes since the
  ship are a query over history by its key; the agent adds a summary on the
  table and marks the shipment returned.
- **Undo per member.** Each member's undo steps are their own.

Implementation decisions that are open are listed in the
[journal's agenda](agent-handoff-workspace/journal.md).
