# Access service control schema

The D1 database (`CONTROL` binding) behind `rust/tonk-access-service`.
It answers one question on the hot path — may this subject be served —
and holds the billing state that decides it.

Migrations live in `rust/tonk-access-service/migrations/`. The tables
here are the state after all of them; the SQL in each file is the
history, this is the shape.

## Tables

```mermaid
erDiagram
    plan ||--o{ customer : prices
    account ||--|| customer : subscribes
    customer ||--o{ subscription : provides

    plan {
        TEXT id PK "not a DID: an opaque plan id like trial@2026-08"
        TEXT name
        INTEGER credit_limit
        INTEGER term "days on this plan, null is open-ended"
        INTEGER may_sponsor
        INTEGER read_rate "credits per operation"
        INTEGER write_rate
        INTEGER write_byte_rate
        INTEGER storage_rate "credits per GB per cycle"
        INTEGER compute_rate
        TEXT stripe_price "null on an unpaid plan"
    }

    customer {
        TEXT account PK "DID (did:key) of the ACCOUNT: identity and subscription are fused"
        TEXT email UK
        TEXT ledger "DID (did:key), nullable: the space this service replicates accounting into"
        TEXT status "enum: Registered | Active | Suspended"
        TEXT plan FK "plan.id, not a DID"
        INTEGER verified_at "activation time, 0 while Registered"
        INTEGER activation_sent_at "when the link was last emailed; rate-limits resends"
        TEXT terms_version
        INTEGER terms_accepted_at
        INTEGER credit_limit "override, null uses the plan"
        INTEGER cycle_anchor_at "periods derive from it"
        TEXT limit_code "null when under limit"
        INTEGER limit_resets_at
        TEXT stripe_customer "Stripe id, not a DID"
    }

    subscription {
        TEXT consumer PK "DID (did:key) this subscription is for"
        TEXT provider FK "DID (did:key): the customer who pays; required"
        TEXT kind "enum: space | customer | custody"
        INTEGER registered_at
        TEXT creation_grant "signed ownership receipt with a space key encrypted for the customer"
        INTEGER expires_at "when the subscription expires; null never does"
        INTEGER archived_at "when the data was dropped for non-payment; the row stays for billing"
        TEXT suspend_code "set while suspended; the reason a client matches on"
        TEXT suspend_message "what to tell a person"
        INTEGER suspend_until_at "when the suspension lifts itself; null with a code set is indefinite"
        INTEGER size "last measurement"
        INTEGER measured_at
        INTEGER deleted_at "when deletion began; the row goes when it finishes"
    }

    personal_invite {
        TEXT space PK "DID (did:key) of the shared space"
        TEXT inviter PK "DID (did:key) of the inviting account"
        INTEGER revision "strictly increases on every change"
        TEXT state "private JSON with request token, authority, queue, grants and exclusions"
    }

    admission_revocation {
        TEXT target PK "CID of the withdrawn delegation"
        TEXT principal PK "DID (did:key) of the revoking principal"
    }

    email_invitation {
        TEXT id PK "not a DID: 32 random bytes, hex"
        TEXT sender "DID (did:key) of the sending account"
        TEXT email "normalized address the invitation is for"
        TEXT space "DID (did:key) of the space shared"
        INTEGER created_at
        INTEGER expires_at "latest claim time"
        TEXT original "the signed grant, base58; null until published"
        TEXT recipient "DID (did:key) of the claiming account; set with completed"
        TEXT completed "the completed chain, base58; set with recipient"
        INTEGER sent_at "transport acknowledgement; null until sent"
        INTEGER cancelled "0 or 1"
        INTEGER attempts "transport attempts, at most three"
        INTEGER next_attempt_at "delivery lease and cooldown"
    }

    oauth_authorization {
        TEXT request PK "not a DID: hex SHA-256 of the handle the approval page carries"
        TEXT browser "hex SHA-256 of the cookie binding the request to one browser"
        TEXT client_id "OAuth client: a metadata document URL or a signed registration, not a DID"
        TEXT client_name "shown on the approval page"
        TEXT registration "enum: metadata-document | dynamic"
        TEXT redirect_uri "the callback the code goes to, verbatim"
        TEXT state "the client's, returned with the code"
        TEXT resource "this origin's /mcp"
        TEXT challenge "PKCE S256 code_challenge"
        INTEGER expires_at "the approval page's deadline, then the code's"
        TEXT code UK "hex SHA-256 of the code; null until approved"
        TEXT token "the finished token, sealed under the code; set with code"
    }
```

`account` is drawn above but is **not a table**. `customer.did` is the
account DID, so identity and subscription share a primary key. That
fusion is deliberate for now and has a consequence worth knowing: an
account has exactly one subscription, forever, with no history of a
lapsed one. Splitting them is the change to make when an account needs
a second subscription or a cancelled one has to be kept.

`email_invitation` and `oauth_authorization` stand apart: neither is
read by the gate, and neither references another table. An invitation
names its sender and recipient by DID, and is completed only while a
customer with the invited address is `Active`, which the completing
statement checks rather than a foreign key.

## Personal invitations

Each inviting account has at most one mailbox per space. Keep the
revision across resets so an offline device cannot overwrite a newer
queue or publish a second result. Treat the state as confidential.
Deleting a subscription clears its personal invitation state to JSON
`null` and increments the revision. Reprovisioning the same space can
create a fresh link without reviving a previous token or pending request.
The access service checks each admission write against
`admission_revocation` in the same statement. A withdrawal enters this
table before propagation to the existing KV index. The principal matters
because only certain issuers and the recipient can revoke each hop.

## OAuth authorizations

`oauth_authorization` holds one OAuth authorization for `/mcp`, from
`/authorize` until `/token` collects it (`src/oauth.rs`). A row is
written pending, with `code` and `token` null, and the approval page has
ten minutes. When it posts the finished token, the row gains both and
`expires_at` moves to a minute later; `/token` then deletes it in the
same statement that matches the code, the client, the callback, the
resource and the PKCE challenge, so a code redeems at most once. A
refusal deletes the pending row. Lapsed rows are removed whenever a new
authorization begins.

Every secret is held as a hash, and the token is sealed under a key
derived from the code. That is the point of the shape: D1 keeps history
(Time Travel), and the token is a session credential with no expiry, so
a row read without the code must open nothing. The code itself only
ever travels in the redirect to the client and back.

Registered clients have no table. A dynamically registered `client_id`
carries its own metadata, signed by the service; see
`src/oauth/client.rs`.

## What decides service

`provisioning::screen` runs before every presign and asks only about the
**subject**, never the command.

Every subject has a subscription, and every subscription is served on
the strength of its provider's status. Green is served, amber is a
refusal the client should retry (`Recourse::Retry`), red is one it
should not (`Recourse::None`):

```mermaid
flowchart TD
    A["subject DID"] --> D{"subscription row?"}
    D -->|none| E["denied: not provisioned"]
    D -->|found| X{"deleted_at set?"}
    X -->|yes| G1["denied: being deleted"]
    X -->|no| AR{"archived_at set?"}
    AR -->|yes| G2["denied: archived"]
    AR -->|no| SU{"suspend_code set?"}
    SU -->|"yes, deadline not passed"| G3["suspended: retry after the deadline"]
    SU -->|"yes, indefinitely"| G5["denied: suspended, with the reason"]
    SU -->|"no, or the deadline passed"| F{"expires_at passed?"}
    F -->|yes| G4["denied: the subscription expired"]
    F -->|no| Z{"customer.status of its provider"}
    Z -->|Active| K["served"]
    Z -->|Registered| L["awaiting activation: retry after the email"]
    Z -->|Suspended| M["denied: the customer is suspended"]

    classDef ok fill:#1f6f43,stroke:#124a2c,color:#ffffff
    classDef retry fill:#8a6d3b,stroke:#5d4826,color:#ffffff
    classDef denied fill:#8c2f2f,stroke:#5e1f1f,color:#ffffff
    class K ok
    class G3,L retry
    class E,G1,G2,G4,G5,M denied
```

An account is not a special case here: enrollment writes it a
self-provided subscription row (`consumer = provider`), so "the
provider's status" is its own. `screen` does look the subject up as a
customer first, but only to save a hop — the subscription path reaches
the same verdict one join later.

This is **one query** (`SELECT_SERVABILITY`): a `LEFT JOIN` from the
asked-for DID to `customer`, to `subscription`, and on to the
provider's `customer`. Read in three separate steps it could see a customer that
activates between the first and the last, and it would cost three round
trips on a path that runs before every presign.

On the worker the query runs behind the cache tier `plan/Access
metering.md` §11 specifies: an isolate cache, then `SERVABILITY_KV`,
and D1 only on a miss, with the derived verdict written back under an
absolute `not_after` (generous for a permit, short for a denial). The
registration commands write the fresh verdict through after their D1
commit, and deprovisioning deletes the key. The funding axes (§11.1 —
sponsorships, usage, plan rates) still await the increment that brings
those tables; the cached value is today's verdict, no more.

Because the gate is subject-level, it cannot serve a read while refusing
a write. Anything needing that distinction has to come from the
delegation chain, not from a status column.

## Changing a subscription

Nothing edits these rows directly. Every column the gate reads is
written by a command, and each command is a UCAN invocation arriving at
the same `/ucan/` endpoint as everything else.

The three operator commands take the service's own DID as subject: they
are its decisions about a customer, not anything the customer
authorizes, so only a key the service delegated to can invoke one. A
customer invoking `suspend` on a space they own is refused.

| Command | Writes | Data | Row | Comes back |
|---|---|---|---|---|
| `/use/put/subscription/suspend` | `suspend_code`, `suspend_message`, `suspend_until_at` | kept | kept | on resume, or when the deadline passes |
| `/use/put/subscription/resume` | clears all three | kept | kept | — |
| `/use/put/subscription/archive` | `archived_at` | dropped | kept, for billing | on re-provisioning |
| `/provider/add` | the row itself | — | created | — |
| `/custody/add` | the custody cell, then the row (`kind` custody), for an `Active` customer only | written | created | — |
| `/provider/remove` | `deleted_at`, then removes the row | dropped | removed | no |
| `/void/customer/purge` | `deleted_at` on every row the customer provides in one write, then removes them and the customer | dropped | removed | no |

Deletion is the customer's own request rather than an operator's, which
is why it lives under `/provider` rather than in the
`/use/put/subscription` namespace. The purge lives under `/void`, the
destructive level of the capability hierarchy, so no `/use` grant
reaches it; the denial is its atomic step, and a purge that fails
partway leaves a service that serves nothing and rows a retry resumes
from. The confirmation screen reads its scope from the account db, not
from the service. `expires_at` has no command yet: renewal is the
increment that will write it.

```mermaid
stateDiagram-v2
    [*] --> Served: /provider/add
    [*] --> Served: /custody/add
    Served --> Suspended: /use/put/subscription/suspend
    Suspended --> Served: /use/put/subscription/resume
    Suspended --> Served: suspend_until_at passes
    Served --> Archived: /use/put/subscription/archive
    Archived --> Served: /provider/add
    Served --> Deleting: /provider/remove
    Suspended --> Deleting: /provider/remove
    Archived --> Deleting: /provider/remove
    Deleting --> [*]: the purge finishes and the row goes
```

Served here means the subscription itself raises no objection. Whether a
request is actually answered still depends on the provider's
`customer.status`, which the gate reads last.

## Registration lifecycle

```mermaid
stateDiagram-v2
    [*] --> Registered: /customer/enroll
    Registered --> Registered: resend the activation link
    Registered --> Active: /customer/activate
    Active --> Suspended: no command yet
    Suspended --> Active: no command yet
```

Suspending a whole customer withdraws service from everything they
provide, where `/use/put/subscription/suspend` withdraws it from one
space. Nothing writes it: there is no handler, so the state is reachable
only by editing the column. Its command belongs beside the subscription
ones when it arrives.

`Registered` means enrolled with the activation link unopened. Nothing
is served in that state — not the customer's own account space, not any
consumer it provides. Consumers may be *added* while `Registered`
(`plan/Access metering.md` §3.3); only serving waits.

## Roles

Three relationships that a single word would blur:

| Role | Column | Meaning | Cardinality |
|---|---|---|---|
| Provider | `subscription.provider` | who pays for it | exactly one, required |
| Sponsor | *(not yet built)* | pledges credits to a subscription it does not provide | zero or more |

There is no separate owner. Nothing transfers a space to a different
payer, so the customer paying for one is the account whose data it is,
and a second column would hold the same value on every write. Deletion
authority and inventory both read `provider`.

`provider` is required. A subscription names who pays for it, so a row
with nobody paying is not one — deleting a customer takes its
subscriptions with it rather than blanking them. Nothing therefore marks
a purged space DID as spent, and provisioning it again succeeds: only
the holder of that space's key can present the DID at all.

## Not yet built

`plan/Access metering.md` specifies `sponsorship`, `usage`, `ledger`,
and `run`. They arrive with the increments that read them.

A `space` table (`subject` PK, `account`) arrives the day owner and
provider are allowed to differ — when someone may pay for a space they
do not own, or a space may have several providers. Ownership then has
nowhere to live on a subscription row: several subscriptions per space
would each carry a copy with nothing keeping them in step. Its key is
`subject` alone rather than `(subject, account)`, since one space has
one owner and a composite key would quietly permit co-ownership.

Note that `ledger` names two different things: the planned D1 table
(authoritative accounting) and `customer.ledger` (the space this service
replicates that accounting into, which the account may read but not
write). D1 stays authoritative.

`customer.ledger` is nullable, and the receipt's field is
`Option<Ledger>` to match. A deployment that replicates nothing has no
ledger space to name, and a receipt synthesized locally — the worker's
answer for an already-active customer — names neither a provider nor a
ledger, because it learned about neither. Absent means "not stated
here", never "none exists".

## Kinds of subscription

- `space` — an ordinary tonk space. The default.
- `customer` — the account's own space, written at enrollment.
- `custody` — a passkey's custody principal. One per passkey, so an
  account has as many as it has authenticators. Reservations here
  **must** expire: the DID is PRF-derived and therefore stable, so a
  lapsed reservation is re-derived by the same passkey on a new device,
  which is the recovery case. Only the passkey holder can produce that
  DID, so nothing can squat it.
