# Personal invitations

## Hub flow

Open **Manage → Sharing → Create link** and choose read-only or read-and-edit
access. Creating a space leaves sharing off. **Copy link** recovers the current
personal URL. **Other link options** retains explicit legacy and view links.

The recipient opens `/join#personal-v1=…` and requests access from a confirmed
account. The browser keeps a pending marker keyed by account, space and inviter
in local storage. Returning to that link on the same browser can resume an
accepted request after replacement. No token is stored in that marker.

The inviter's visible Sharing panel checks for requests and automatically
signs eligible grants. Reopening the panel resumes processing. **Replace link**
drains outstanding requests before replacing the reviewed generation. If
interrupted after the freeze, reopen Sharing and resume replacement. A count
of grants issued is historical and can include withdrawn access.

The profile-only `PersonalInvite` command resolves the trusted service,
performs the protocol below and writes results to the profile overlay.
Only a confirmed grant imported through the ordinary join path opens the
recipient's space. The browser regression is in
[`hub.test.mjs`](../tests/e2e/hosted-agent/hub.test.mjs).

## Backend contract

Use [the Rust client](../rust/tonk-invite/src/personal.rs) with the space’s
trusted access service. Send the CBOR container returned by
`Device::request` to `POST /ucan/` as `application/cbor`. Expect JSON.
Keep request bodies, link fragments, management responses and grants out
of logs and analytics. The primary control database stores the bearer
token, queue and issued chains in private service state. It is trusted
to order and report claims. It has no new key or delegation to sign
space access.

The account invocation uses command `/personal-invite`. Its single
`request` string is serialized JSON containing `slot` (space and
inviter DIDs), `action` (tagged by `op`) and optional `authority`
(the base58 management invocation). The device helper constructs both.
The audience of each invocation is its subject: the account for the
request, the space for `authority`. Do not send these credentials to a
host selected by an untrusted link.

A device presents a signed account invocation and the account’s direct
device delegation. Management also requires a verified write invocation
from that signer, through the same account, for this space. Use the same
authority path to the inviting account on all devices. A different device
leaf is allowed. A different upstream path, a read-only path, unsupported
policy, expired proof or unavailable verifier must stop settlement.
Use a confirmed account at this service. Possession of a roster entry
or a fragment alone cannot acquire data.

| Operation | Result and caller responsibility |
| --- | --- |
| `Get { scope, expires }` | Create once or return the current `Impact`. Initial scope is Read or Write. Expiry is Unix seconds or null, capped by upstream authority. Existing scope and deadline win. Copy only a present link via `Link::url`. |
| `Inspect` | Same account-private snapshot without creating anything. Show pending accounts separately from issued paths. `issued` lists account and grant CID, including paths that may have expired or been revoked. |
| `Claim { token }` | Decode the fragment with `Link::parse`. Sign as the recipient. Save the slot for recovery. A local request has no place in the queue until the service records it. |
| `Poll` | Recover the signed-in account’s result, even after reset. No bearer token needed. |
| `Device::sync(..., None, post)` | Inviter refreshes the queue, signs an independent grant per eligible account and submits each result. Run when online and sharing is active. |
| `Device::sync(..., Some(generation), post)` | Reset the reviewed generation. Freeze it, settle the frozen queue and replace the token. Use the same generation on retry. |
| `Block { revision, account }` | Cancel that pending request or prevent retrieval and further admission through this inviter. For an issued grant, also revoke the grant through the existing authorized removal flow. |

The recipient sees `{"status":"pending"}` while waiting. An offline
inviter delays confirmation. No provisional sync is possible. A
`confirmed` response carries the base58 delegation container in `grant`.
Use `Admission::receive` with the expected slot, account and remote.
Import the resulting scoped invite via ordinary join and sync. Only
report successful access after that succeeds. The signed chain preserves
the issuing device, upstream restrictions and deadline. Revocation of
any dependency can still end sync.

## Ordering and recovery

The successful conditional primary write of `Freeze` is the cutoff.
A racing claim either commits first and must be accounted for, or
loses and cannot enter. Local timestamps never decide. A frozen slot
rejects every token presentation and has no copyable link. An already
queued or confirmed account recovers its result with `Poll`.

For each pending account, `Prepare` rechecks account status, device
expiry and withdrawal. It conditionally records the account and signer
at a new revision before the client signs. The five-minute request
expiry applies at submission. The accepted request can wait offline for
longer. A device whose underlying authority has expired or been revoked
cannot be promoted. The `declined` list records invalidated requests.
A storage error leaves the queue intact. Another inviter device can
repeat preparation if the first one went offline.

At `Settle` the service checks the exact revision,
recipient, signed chain prefix, command and deadline before publishing a
grant. Rotation requires a drained frozen generation. Retiring the old
token and installing the next one happen in one write. Issued grants
do not contain the token. Another inviter has a separate row.

On a timeout or HTTP 409, inspect again. A newer generation means the
reviewed link was already replaced. Resume a frozen generation from its
remaining queue. On 503 wait for authority or storage to recover. On 403
recheck authority. A missing or expired request returns 410. An
unwanted pending account can be explicitly blocked. Never sign from a
cached list or release speculative settlement bytes. Only the durable
mailbox delivers grants. As with manual sharing, an authorized inviter
can independently delegate outside this protocol.

Once a grant has been issued, this slot never automatically replaces
it, even after a reset. To restore access deliberately, use a separate
scoped invitation. A new account or another inviter is a separate path. Audit other inviters, legacy URLs, direct grants, agents
and public access separately. An account exclusion cannot identify a
new account owned by the same person. Existing permits, local copies
and KV propagation retain their normal semantics.

## Compatibility and limits

The fragment `#personal-v1=...` carries a request token with no UCAN
authority. Legacy open invites and tickets still contain key material.
Revoking those can break sync for dependent members. Do not relabel
them, auto-migrate a roster or use a legacy fallback. Scoped, email,
agent and public access keep their existing entry points.

Apply migration 0010 before enabling the protocol. All revocation
writers must use the synchronous fence before relying on it. Historical
withdrawals still depend on the existing index. The mailbox currently
limits pending accounts to 128 and serialized state to 1,000,000 bytes.
Capacity, changed authority paths and expired slots require intervention.
Requests wait while the inviter has Sharing closed. No always-on signer is installed.

## Native verification

Run from the repository root.

```sh
nix develop . -c cargo test --locked -p tonk-access-service --features helpers --lib personal
nix develop . -c cargo test --locked -p tonk-access-service -p tonk-invite --features tonk-access-service/integration-tests --lib --test access_service
nix develop . -c cargo check --locked -p tonk-access-service --target wasm32-unknown-unknown
```
