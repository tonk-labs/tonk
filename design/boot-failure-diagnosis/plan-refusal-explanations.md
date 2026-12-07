# Plan: explaining a refused request

Part of [boot-failure-diagnosis](../boot-failure-diagnosis.md). The visual
sketches are on the canvas "Delegation chain sketches" (boards A to G);
board F is the one this plan builds towards, board G its report.

## What a refusal screen needs

To draw board F and to make its report reproducible, the page needs, for one
refused request:

1. **The kind of refusal and its values**: expired at, not valid before,
   the claimed and authorized command or audience, the revoked certificate.
2. **The invocation**: its command, subject, issuer, arguments, and when it
   was issued.
3. **The chain**: each delegation's issuer, audience, command, policy and
   window, in order from the space to the invoker.
4. **Which link failed.**
5. **A name for every principal**, or a fallback when there is none.
6. **Both clocks**: the server's `at` and this browser's time.

## Where each piece is today

Checked against dialog-db `e444fd912` and tonk `aa6716ddc`.

| Piece | Exists | Lost at |
|---|---|---|
| 1. kind and values | `AuthorizeError` crosses the wire as tagged JSON with its fields (`dialog-capability/src/access.rs:707`) | `classified_service_failure` (`tonk-worker/src/router/sync.rs:453`) turns it into a code and a fixed message. `Expired`, `NotValidBefore`, `CommandEscalation`, `PolicyViolation`, `InvalidAudience`, `InvalidSignature`, `Stale`, `Replayed` and `Malformed` all become `UPSTREAM_ERROR` 502. An expired session is reported as an upstream failure. |
| 2. invocation | Built in `UcanFork::authorize` (`dialog-remote-ucan/src/site.rs:89`) and in hand in `exchange` (`dialog-remote-ucan/src/provider.rs:343`) when the answer arrives | Not attached to the error; dropped when `exchange` returns |
| 3. chain | Same: `authorization.invocation().chain()` holds every proof | Same |
| 4. failing link | Only `Revoked.certificate` names one | The verifier checks the intersection of all windows (`dialog-ucan/src/access.rs:221-244`), so it no longer knows which link set the bound |
| 5. names | Space names (profile space concept), the roster (`tonk:member`), this profile and operator, invite keys the inviter minted (`tonk:authorization` by membership DID), service DIDs (`did:web` host) | No single resolver; most screens show a role or nothing |
| 6. clocks | Server `at` is in the error | This browser's time is not recorded next to it |

The failing link is mostly recoverable on the client, given piece 3. Each
variant carries a value that matches one link:

| Variant | Matches the link whose |
|---|---|
| `Expired { expiration }` | `exp == expiration` |
| `NotValidBefore { not_before }` | `nbf == not_before` |
| `CommandEscalation { authorized }` | `cmd == authorized` (the narrowest one) |
| `InvalidAudience { claimed }` | `aud == claimed` |
| `InvalidSignature { issuer }` | `iss == issuer` |
| `UnavailableProof { link }` | CID `== link` |
| `Revoked { certificate }` | CID `== certificate` |
| `PolicyViolation { predicate }` | no value matches: re-run each link's policy against the arguments locally |
| `UnprovenSubject` | no link: the chain does not reach the space |

When two links share the value, for example two grants with the same
expiry, the client shows every candidate and says so.

## Plan

Each step is useful without the next.

**Step 1. Stop discarding the refusal (tonk, worker and UI).**

- `TonkWorkerError::Upstream` carries the `AuthorizeError` it came from, as
  an optional `refusal` field next to `code`.
- Give expiry and "not valid yet" their own codes (`CREDENTIAL_EXPIRED`,
  `CREDENTIAL_NOT_YET_VALID`), so the UI can offer renewal.
- Record the refusal in the diagnostics journal, with this browser's time.
- Test: the worker answers an expired chain with `CREDENTIAL_EXPIRED` and
  the expiration it was given, asserted with `matches!`.

**Step 2. Carry the presented chain with the refusal (dialog).**

- A refusal answered by a remote carries what was presented: the
  invocation's command, subject, issuer, issued-at and argument names, and
  per proof its CID, issuer, audience, command, policy and window.
- It goes on the error as an optional boxed `Presented` summary. A full
  container can be large, and the page needs fields, not bytes.
- Add `locate(&Presented, &AuthorizeError) -> Vec<usize>` in `dialog-ucan`
  implementing the matching table above.
- Tests: one per variant, built from a real chain, plus the ambiguous case.
- No wire change: it is client-side only. It changes a public error type,
  so it needs a CHANGELOG entry.

**Step 3. The verifier names the link (dialog, wire).**

- Every chain variant gets `certificate: Option<String>` with
  `#[serde(default, skip_serializing_if = "Option::is_none")]`, as `Revoked`
  already has.
- The time check keeps which proof set each bound.
- An older responder sends no certificate and the client falls back to
  step 2's matching. An older client ignores the field.
- It changes the wire format, so it needs a CHANGELOG entry with a
  compatibility note.
- Optional: step 2 covers most cases. Do it when ambiguous expiries turn up
  in reports.

**Step 4. One resolver for principal names (tonk).**

- `name(did) -> Label { name: Option<String>, role, short }`.
- Names come from: the space name, the roster, this profile and operator,
  invite and share keys this replica minted, agent links, and the `did:web`
  host.
- The fallback: a short key, `z6Mk…9fA`, plus a role read from its place in
  the chain ("an invite key eileen made", "a key irakli gave access to").
  The same key gets the same short label everywhere on a screen.
- The fallback never invents a name.

**Step 5. Arguments without content.**

- Each command shows the argument names it declares.
- Values are shown only for names on an allowlist (digests, counts, cell
  names), with the same rule as the journal's `REPORTABLE_FIELDS`.
- Bytes become size and hash. A payload is never shown or reported.

**Step 6. The screen and its report (tonk UI).**

- Board F for every refusal that has a chain. Boards D's words for refusals
  without one (`Stale`, `Replayed`, `Malformed`, `Declined`).
- "Report this" opens board G. It sends the refusal, the `Presented`
  summary (full DIDs, no names), the build stamp and the journal window, as
  one report to the reports space (task 5 of the topic).
- The report's guidance tells an agent how to rebuild the chain in a test:
  issue the same delegations with the recorded windows and commands, and
  present the recorded invocation at the recorded `at`.

## Open questions

1. **Step 3.** Wait for evidence of ambiguous links before changing the
   wire?

## Decided

- **Names in reports (2026-12-07, maintainer).** A report carries full
  DIDs and no names. Whoever reads it resolves each DID against the spaces
  they can see, with the same resolver as step 4. A DID that resolves to
  nothing is shown as the full `did:key:…`, never shortened, so it can be
  searched for and pasted into a test.
- **Step 2 attaches (2026-12-07, maintainer).** The refusal error carries
  the presented chain. A log record alone was rejected: the screen needs
  the chain when it renders, not from a log afterwards.
- **Where it shows (2026-12-07, maintainer).** Wherever a space is
  unusable or its writes are failing, not only on the "can't access this
  space" screen. It starts minimal: board D's mark for its kind of failure (a
  small drawing of the chain and where it broke, not an icon) and a one-line reason. It expands to the full
  chain of board F. The same mark and line replace today's join and access
  messages, which pick their wording from a collapsed code and are
  sometimes wrong (S19).
- **Unnamed principals on screen (2026-12-07, maintainer).** Their role in
  the chain plus the start of their `did:key`, which expands to the full
  DID (and copies it).
- **The code for command escalation (2026-12-07).** `COMMAND_ESCALATION`,
  the name dialog already uses for this refusal (`CommandEscalation`):
  the grant covers a narrower command than the one requested, for example
  `/use/get` presented for `/use/put/memory/cell`.
- **Wording (2026-12-07, maintainer).** A lapsed grant "expired"; never
  "ran out".
