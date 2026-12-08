# Direction: agent handoff workspace

**Problem.** A team working out what an agent should do cannot hand that work
over without flattening it, and cannot tell afterwards what the agent did.

## Where a member's identity lives

Claim ids refer to the [claims ledger](claims.md).

| Decision: where members' identities live, and so who signs each change, for: the problem above | | | | | |
|---|---|---|---|---|---|
| criterion \ approach | **Status quo**: one server, one key, no sign-in | **Session per member**: hosted server, each member writes through its own session of the server's peer | **Members hold keys**: each member's key is delegated write access; the server verifies | **Author as data**: one key, an author attribute set on each write | **Port to Tonk**: rebuild pages, databases and tables on Tonk's accounts and agent connectors |
| every change traces to a member (use cases 2, 7) | 🔴 every revision has the same issuer (F1) | 🟢 each revision names the member's session key as issuer, with its own origin; shown working (F3) | 🟢 each revision names a key only the member holds | 🟡 a field every write path must set; any writer can set it to anyone; history's issuer is still the one key | 🟢 Tonk members and agents each have their own DID |
| what an attribution proves | nothing | the server attests the member made the change; the server holds every key (F5, H1) | the member signed it | the server wrote a field | the member signed it, through Tonk's custody |
| teammates on other machines (use case 1) | 🔴 one machine, no sign-in (F8) | one hosted server; browsers and MCP clients over HTTPS; needs sign-in | each browser and agent keeps a key; ? how a browser holds one for this clone | same as session per member | 🟢 exists |
| connecting an agent (use case 3) | anyone who can reach the port | a per-agent bearer token on the MCP connection (F10) | ? the agent needs a key and a delegation, and an MCP client to present them | same as session per member | 🟢 exists, agents join "as themselves" |
| what is rebuilt | nothing | sign-in, a member list, a session per member in `Store`, per-member undo | everything in session per member, plus key custody on each client and delegation; ? whether dialog checks a delegated writer of local storage (F5) | sign-in, a member list, the field on every `Change` | 🔴 pages, databases, the drafting table and their tools, in another data model |
| moving to members holding keys later | n/a | history keeps old issuers; new revisions come from new keys; members map from DID to member either way (H5) | n/a | old changes have no signed author | n/a |
| removing a member | n/a | revoke the token; past changes stay attributed | revoke the delegation | revoke the token | 🟢 exists |

**Decided** (Jack, 2026-12-08): session per member. It is the only column that traces every
change to a member through Dialog's own history (F3) and rebuilds no
data model. It rests on H1 (server attestation is enough for the test); if
H1 is refuted, members holding keys is the next column, and H5 says the data
model carries over. Porting to Tonk rebuilds the parts the test is about,
for identity features the test can get more cheaply. Author as data was the
fallback if the spike had failed; it did not.

## Scope

Not taken on for this test:

- members signing with their own keys (H1, H5);
- permissions finer than "a member can change anything": read-only members,
  per-page access;
- notifying an agent that it has been shipped something; the person who
  owns the agent gives it the link;
- sync with sources outside the workspace (backfilled by hand, Jack,
  2026-12-08);
- an approval step before shipping (O3).
