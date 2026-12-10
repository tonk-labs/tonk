# Glossary: agent handoff workspace

- **Workspace.** The one Dialog repository the server keeps, branch `main`,
  and everything in it: pages, databases, drafting tables, members.
- **Member.** A person or an agent that can change the workspace. Each has
  its own session key, and history names that key as the issuer of what
  it wrote. An agent member has an owner, the person who connected it.
- **Session key.** The key a member writes with, derived by the server from
  its peer key and the member's id. Held by the server, not the member.
- **Drafting table.** A page whose layout is a tldraw canvas; each shape is
  a child entity in the workspace.
- **Spec.** The frame on a drafting table that says what is to be done.
  Everything else on the table is context.
- **Entry point.** The drafting table, live, as an agent reads it: spec
  first, then the rest of the canvas ordered by distance, cards resolved to
  what they point at.
- **Ship.** Finalizing a table for an agent. It records a shipment; it
  copies nothing.
- **Shipment.** The fact a ship leaves on the table: by whom, when, to which
  agent, which frame is the spec, the branch head at that moment, and a
  status (shipped, returned, closed).
- **Return.** What an agent hands back: the changes it made since the ship,
  read from history by its key, and the summary it writes on the table.
- **Attribution.** Which member made a change, read from the issuer of the
  revision that made it. Not a field anyone writes.
