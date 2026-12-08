# Design: how members sign in

**Problem it serves.** Every change must trace to the member who made it
(use case 2), so the server has to know which member sent each request:
from a teammate's browser on another machine (use case 1) and from a
connected agent's MCP client (use case 3). Today it knows nothing (F8).

Claim ids refer to the [claims ledger](claims.md).

| Decision: how the server knows which member sent a request | | | | | |
|---|---|---|---|---|---|
| criterion \ approach | **Invite link → member token**: a member's one-time link sets a long-lived token as a cookie; an agent gets the same kind of token as a bearer header | **Email code**: a member types their address and receives a one-time code | **Passkey**: WebAuthn on each device, registered through an invite | **GitHub sign-in**: OAuth against a GitHub app; members are GitHub accounts | **Shared password + name**: one workspace password, then pick who you are |
| tells members apart | 🟢 a token per member, 32 random bytes; whoever holds the link or cookie is that member | 🟢 whoever reads the mailbox is that member | 🟢 a key held by the member's device | 🟢 whoever controls the GitHub account | 🔴 anyone with the password can pick any name; attribution would rest on honesty |
| agents (use case 3) | 🟢 the same token type, sent as `Authorization: Bearer` (F10); one check for browsers and agents | a second mechanism for agents is still needed | a second mechanism for agents is still needed | a second mechanism for agents is still needed | the password as a bearer; agents indistinguishable from each other |
| what it depends on | nothing outside the server | 🟡 a mail-sending service and an account with it; teammates' email addresses held by the server | 🟡 HTTPS on a stable hostname, since a passkey is bound to the domain (see [hosting](design-hosting.md)); a WebAuthn library on the server | 🟡 a registered GitHub OAuth app with a fixed callback URL; every teammate has a GitHub account | nothing |
| a new device, or a cleared cookie | the owner issues a new invite; the old token keeps working until revoked | 🟢 sign in again from anywhere | register the new device, from a signed-in one or a new invite | 🟢 sign in again | 🟢 type the password |
| a leaked credential | the link or token works for whoever has it until revoked; links are one-time, so a used link is dead | a leaked code expires in minutes | nothing to leak but the device | the GitHub session | 🔴 one password for everyone; changing it signs everyone out |
| removing a member | delete their tokens | remove their address | delete their passkeys | remove their GitHub id | 🔴 not possible per member |
| what is built | invites, tokens, a cookie, a bearer check, a member list | the same, plus mail and code expiry | the same, plus WebAuthn registration and assertion | the same, plus the OAuth flow | a password check and a name picker |
| path to members holding keys (H5) | none; tokens prove nothing about keys | none | 🟢 a passkey can derive a key (PRF), as tonk-identity does | none | none |

**Decided** (Jack, 2026-12-08): invite link → member token. It is the only column where
browsers and agents use one mechanism, and it depends on nothing outside
the server. It costs a re-invite when someone changes device, which a
three-person test can absorb. Passkeys are the step if members later hold
their own keys (H5); they need a stable HTTPS hostname, which the hosting
decision should not rule out.

## The shape, if proposed is taken

- **Member token.** 32 random bytes, shown once. The server keeps a hash of
  each token and the member it belongs to, in a file in its data directory,
  not in the workspace: every member's tools can read the workspace.
- **Invite.** The owner (or any person member) creates a person member and
  gets a link, `<host>/join#<code>`. The code is in the fragment so it does
  not appear in server or proxy logs. Opening it exchanges the code for a
  member token set as an `HttpOnly`, `SameSite=Lax` cookie, `Secure` when
  served over HTTPS, and the code is spent.
- **Connect an agent.** A person creates an agent member they own, and gets
  a token in a ready-to-paste
  `claude mcp add --transport http <name> <host>/mcp --header "Authorization: Bearer <token>"`.
  Shown once.
- **Every request** without a valid cookie or bearer gets 401, except the
  join page and static files. The member found becomes the request's
  author, beside the existing per-tab `ORIGIN` (F7).
- **The first member.** The server prints a one-time owner invite on first
  start, as many self-hosted tools do.
