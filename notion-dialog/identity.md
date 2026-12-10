# Identity, access and persistence

How people and agents prove they may use a notion-dialog workspace, and how
the workspace survives a preview container being replaced. The model follows
tonk's: passkeys hold an account key, and access is a chain of UCAN
delegations rooted in the workspace's own key.

## Keys

- **Workspace.** The server generates an Ed25519 key once (`workspace.key` in
  the data directory). Its `did:key` is the subject of every delegation.
- **Account.** Each person's account is a random 32-byte secret made in the
  browser. The account signing key is Ed25519 from
  HKDF-SHA256(secret, info `tonk/sign/v1`), as in tonk.
- **Passkey custody.** The secret never reaches the server in the clear. A
  passkey with the PRF extension gives two outputs: one derives a custody key
  (its DID names the envelope), the other an AES-GCM key that wraps the
  secret. The server stores only custody DID -> envelope and hands an
  envelope back only for a signature by that custody key.
- **Device.** Each browser keeps a non-extractable Ed25519 key in IndexedDB.
  The account delegates to it (`/`, any subject, no expiry), so a returning
  browser signs in without touching the passkey.

## Delegations

| Grant   | Issuer           | Audience        | Command                    | Expiry   |
| ------- | ---------------- | --------------- | -------------------------- | -------- |
| Member  | workspace        | account         | level                      | none     |
| Device  | account          | device          | `/`                        | none     |
| Agent   | account          | agent key       | level (not admin)          | required |
| Invite  | inviter's device | ephemeral key   | level                      | required |

Levels are commands: read `/use/get`, write `/use`, admin `/`. A session's
level is the effective command of its whole chain, so an agent or invite can
never exceed the person who issued it.

Every request is checked against the chain each time: signatures, time
bounds, subject, and the server's revocation set. Revoking a grant revokes
everything beneath it, so removing a member also cuts off their devices,
agents and open invites.

## Flows

- **First owner.** With no owner yet, the server prints a claim link
  (`/join#<code>`). The code derives an ephemeral key holding an in-memory
  admin invite; whoever opens it first creates a passkey and becomes owner.
  Set `NOTION_DIALOG_SIGN_IN_CODE` to fix the code, otherwise it is random.
- **Invite.** An admin picks a name and level. The browser makes an ephemeral
  key, delegates to it from its device, and puts the seed in the link's
  fragment (never sent to the server). The invitee proves the key, creates a
  passkey, and the server signs workspace -> their account.
- **Sign in.** The browser asks for a challenge, signs it with its device key
  (sending the account -> device delegation the first time), and gets an
  HttpOnly session cookie for 12 hours. A new browser unlocks the account
  from its passkey.
- **Agents.** Settings -> Agents delegates from your account to a fresh agent
  key for up to the chosen number of days. The token is the agent's seed;
  MCP clients send it as `Authorization: Bearer nd_agent_...`. Revoking it, or
  removing its person, stops it immediately.

The server checks reads and writes per command: `/api` and MCP tools that
change anything need write.

## Persistence on Cloudflare

A container's disk is lost when it is replaced, so the Worker's Durable
Object keeps the workspace in its SQLite storage. When
`NOTION_DIALOG_MIRROR_KEY` and `NOTION_DIALOG_RESTORE` are set, the server
starts in a restore phase and serves nothing until the Durable Object has
written back its saved files. After that the Durable Object pulls a snapshot
about 1.5 s after each change and before the container sleeps. Content-
addressed files are copied once; mutable files are copied whole under the
store's write lock. `/_mirror/*` needs the mirror key and is blocked at the
Worker.

## Running locally

```sh
cargo run -p notion-dialog -- --data ./data
```

Open the printed claim link on `http://localhost:<port>`, not `127.0.0.1`:
WebAuthn needs a domain, and localhost is the one browsers allow without
https. Passkeys need PRF support (iCloud Keychain, Google Password Manager,
1Password, recent Chrome and Safari).

End-to-end test (headless Chrome with virtual PRF authenticators, covering
claim, invites, levels, agents, revocation and restart-and-restore):

```sh
cargo build -p notion-dialog && node web/test/identity.e2e.mjs
```

## Deployments

- **PR previews** take their claim code from `NOTION_DIALOG_CLAIM_CODE` if the
  secret is set, otherwise a per-PR code, and post the claim link in the PR
  comment. The repository is public, so claim a preview promptly.
- **Team workspace**: pushes to `notion-dialog-team` deploy the
  `notion-dialog-team` worker. It requires `NOTION_DIALOG_TEAM_CLAIM_CODE`
  and never prints its claim link.

## Known gaps

- Sign-in, unlock and claim prove keys with domain-separated Ed25519
  signatures, not UCAN invocations. Revocation is recorded by the server
  rather than published as signed `/ucan/revoke` records.
- History authorship is attested by the server from the session, not signed
  per change.
- `access.json` lives beside the dialog repository, not in it.
- No recovery phrase: losing every passkey and device loses the account (an
  admin can invite the person again).
