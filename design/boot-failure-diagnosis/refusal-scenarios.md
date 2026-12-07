# Refusal scenarios

Every way a request can be refused, as a scenario a test can reproduce.
Part of [plan-refusal-explanations.md](plan-refusal-explanations.md); the
step numbers below refer to that plan.

Each scenario says:

- **Setup:** how to get the refusal.
- **Refusal:** the `AuthorizeError` the server answers with
  (`dialog-capability/src/access.rs:707`).
- **Today:** what the tonk worker turns it into (`classified_service_failure`,
  `tonk-worker/src/router/sync.rs:453`).
- **Expected:** after the plan: the code, the failing link, the screen
  (sketch boards A to G), what the person can do, and what the report
  carries.
- **Tests:** where each assertion belongs.

The general rules for every scenario follow `.claude/rules/authority-tests.md`
in dialog-db:

- Perform the request as the principal the scenario names, not a stand-in.
- Assert the variant with `matches!`, never `is_err()`.
- Check that a refused write wrote nothing.

Unless a scenario says otherwise, the chain is the usual browser chain:
space → account → profile ("this browser") → operator ("session") →
invocation. Link indexes count from 0 at the space's grant.

## Test levels

| Level | What it proves | Where |
|---|---|---|
| L1, locate | `locate(&Presented, &AuthorizeError)` picks the right link from a real chain (plan step 2) | `dialog-ucan`, unit tests next to the new function |
| L2, carry | a refusal from a remote comes back with its `Presented` summary (plan step 2) | `dialog-remote-ucan/src/test.rs`, beside `it_refuses_a_running_watch_once_its_delegation_is_revoked` (line 1731) |
| L3, classify | the worker keeps the refusal and gives it the right code (plan step 1) | `tonk-worker/src/router/sync.rs` tests, beside `it_classifies_revocation_from_the_typed_reason` (line 2542) |
| L4, end to end | a real server refuses a real chain and the worker surfaces it | `tonk-access-service/tests/access_service/ucan_integration.rs` (already builds an expired refusal near line 487). Cross-target per dialog-db `.claude/rules/cross-target-integration-tests.md` where the client must also run on wasm |
| L5, screen | the page draws the scenario and "report this" sends the bundle | `rust/tonk-ui/tests/*.test.mjs` for the plain-JS parts. Use the `run-app` skill for the real app |

## Scenarios

### S1. Session expired

- **Setup:** the operator's grant from the profile has `exp` in the past.
  In practice a laptop asleep or a tab left open past the session window.
  In a test, issue the operator delegation with `exp = now - 3 days` and
  invoke `/use/get/archive/block`.
- **Refusal:** `Expired { expiration, at }`, where `expiration` is the
  operator grant's `exp`.
- **Today:** `UPSTREAM_ERROR` 502, "the upstream service could not complete
  synchronization". The CLI already treats it as its own case
  (`tonk-cli/src/sync.rs:169`); the worker does not.
- **Expected:**
  - Code `CREDENTIAL_EXPIRED`, with `expiration` and `at` kept.
  - Failing link 3 (profile → operator), matched by `exp == expiration`.
  - Screen: board F with a tick on row 3 and "2d 19h short".
  - Action: "renew session". The profile issues a fresh operator grant and
    the queued writes then sync.
- **Tests:**
  - L1: picks link 3.
  - L3: `CREDENTIAL_EXPIRED` with the fields kept.
  - L4: a real server refusal.
  - L5: board F and renew.

### S2. Account's grant from the space expired

- **Setup:** a time-limited membership or agent grant. The account (or
  agent) grant from the space or inviter has `exp` in the past, and the
  operator grant is fresh.
- **Refusal:** `Expired`, with the earlier link's `exp`.
- **Today:** `UPSTREAM_ERROR` 502.
- **Expected:**
  - `CREDENTIAL_EXPIRED`, failing link 0 or 1.
  - Action: not "renew session", which would not help. Ask whoever granted
    access for a new grant, naming them.
- **Why it matters:** this proves the screen reads the failing link and
  does not assume "the session" from the error kind alone.
- **Tests:** L1, L3, L5.

### S3. Two links expire at the same moment

- **Setup:** two grants in the chain with the same `exp`, for example
  both minted with the same 24h window.
- **Refusal:** `Expired`.
- **Expected:** `locate` returns both indexes, and the screen marks both and
  says it cannot tell which one the server checked. This is the evidence
  that would justify plan step 3 (the server names the link).
- **Tests:** L1 (returns two), L5 (both marked).

### S4. Not valid yet: clock skew

- **Setup:** this device's clock is ahead of the issuer's, or the server's
  is behind. A grant has `nbf` later than the server's `at`.
- **Refusal:** `NotValidBefore { not_before, at }`.
- **Today:** `UPSTREAM_ERROR` 502.
- **Expected:**
  - `CREDENTIAL_NOT_YET_VALID`, failing link matched by `nbf`.
  - The screen shows both clocks: the server's `at` and this browser's time.
  - When the gap is seconds or minutes, say the clock is out of step.
  - Retrying after `not_before` succeeds.
- **Tests:** L1, L3, and L4 with an injected clock.

### S5. Grant revoked, no other chain

- **Setup:** the inviter revokes the invite or share key a member or agent
  joined with (`tonk_remove_member`, or revoking a share link).
- **Refusal:** `Revoked { subject, certificate, revocation }`.
- **Today:** `CREDENTIAL_REVOKED` 403, with `certificate` and `revocation`
  dropped.
- **Expected:**
  - `CREDENTIAL_REVOKED`, failing link matched by CID `== certificate`.
  - Board B: cut at that link, and "who revoked it" from the decoded
    revocation's issuer.
  - No retry is offered.
  - Nothing is written locally beyond the replica status.
- **Tests:** L1, L3 (extend the existing test so it asserts the certificate
  is kept), L4, L5.

### S6. Grant revoked, but another chain still proves

- **Setup:** the holder has two chains to the space, for example joined by
  link and also invited directly. The one presented is revoked.
- **Refusal:** `Revoked`, with a `revocation` that verifies.
- **Expected:**
  - dialog retracts the revoked chain and proves through the other, as it
    already does.
  - The retry succeeds, and no refusal screen is shown.
  - The journal records the retraction.
  - Board B's lower panel is what the screen shows only if the retry also
    fails.
- **Tests:** L2 or L4. Assert the second invocation succeeds and that a
  journal record names the retracted certificate.

### S7. Revocation without evidence

- **Setup:** a responder sends `Revoked` with `certificate` but no
  `revocation`, or a `revocation` that does not verify.
- **Expected:** the holder retracts nothing (dialog's rule). The screen shows
  the refusal as it came, and says the server gave no proof of the
  revocation. The report carries the raw fields.
- **Tests:** L2, L3.

### S8. Asked for more than was granted

- **Setup:** a read-only grant (`/use/get`, for example a read share link or
  a read agent grant) is used to invoke `/use/put/memory/cell`.
- **Refusal:** `CommandEscalation { claimed, authorized }`.
- **Today:** `UPSTREAM_ERROR` 502.
- **Expected:**
  - Code `COMMAND_ESCALATION`.
  - Failing link: the narrowest link with `cmd == authorized`.
  - Board F's command column shows `/use/get` on that row and the struck
    `/put/...` on the request.
  - Action: ask for write access.
  - The refused write left nothing in the remote.
- **Tests:** L1, L3, L4 (assert nothing written).

### S9. Arguments outside the grant's policy

- **Setup:** only if tonk issues grants with policies. Check before
  building this: `grep -rn "policy\|Predicate" rust/` in tonk. In dialog it
  is a delegation whose `pol` rejects the invocation's arguments, for
  example a branch or catalog restriction.
- **Refusal:** `PolicyViolation { predicate }`. No link is named and no
  value matches one.
- **Expected:** `locate` re-runs each link's policy against the recorded
  arguments and returns the link that fails. The screen shows the
  predicate and the argument it rejected.
- **Tests:** L1. L4 only if tonk issues policies.

### S10. The grant names a different holder

- **Setup:** the operator key was rotated, or browser storage was restored
  from another profile, and the cached delegation's `aud` is the old key
  while the invocation is signed by the new one.
- **Refusal:** `InvalidAudience { claimed, authorized }`.
- **Today:** `UPSTREAM_ERROR` 502.
- **Expected:**
  - `CREDENTIAL_MISMATCH`, failing link matched by `aud == claimed`.
  - Action: renew the session, which issues a grant to the current key.
  - The report carries both DIDs, in full.
- **Tests:** L1, L3, L4.

### S11. A signature does not verify

- **Setup:** a stored delegation was corrupted, or a key import mismatched
  the issuer.
- **Refusal:** `InvalidSignature { issuer }`.
- **Expected:**
  - Failing link matched by `iss == issuer`.
  - No action for the person except "report this". This is our bug or
    tampering, never theirs to fix.
  - The report is offered prominently.
- **Tests:** L1, L3.

### S12. The chain cites a grant that was not sent

- **Setup:** a client bug, or the credential store only partly synced: the
  invocation's container lacks a proof one link refers to.
- **Refusal:** `UnavailableProof { link }`.
- **Today:** `SYNC_UNAVAILABLE` 503. Plausible, but it hides a client bug.
- **Expected:**
  - Keep 503 and retry.
  - After the second identical refusal, offer "report this", with `link`
    and the presented CIDs.
- **Tests:** L1 (the CID is not in the chain), L2, L3.

### S13. No chain reaches the space

- **Setup:** a removed member whose revoked chain was dropped, or a space
  joined on another device whose grant has not synced here.
- **Refusal:** `UnprovenSubject { claimed, authorized }`.
- **Today:** `ACCESS_DENIED` 403 (correct), fields dropped.
- **Expected:** no failing link. The screen shows the space and the
  claimant with nothing between them (board D, "no path to the space").
  If this device has never held a chain, say "this device has not been
  given access" and not "access was taken away".
- **Tests:** L3 (fields kept), L4.

### S14. Stale invocation

- **Setup:** the device clock is far behind, or an invocation was built,
  held while offline, and sent later.
- **Refusal:** `Stale { issued_at, at }`.
- **Expected:** not a chain problem. Re-sign and retry once. If it fails
  again, show the clock gap and offer "report this".
- **Tests:** L3, and L4 with an injected clock.

### S15. Replayed invocation

- **Setup:** the same invocation sent twice. dialog's `exchange` deliberately
  never resends a sent invocation (`provider.rs:330`), so this is a
  regression guard.
- **Refusal:** `Replayed { invocation }`.
- **Expected:** treated as a bug. No refusal screen; the request is retried
  with a fresh invocation, and the journal records it with the CID.
- **Tests:** L2. Assert that a lost answer produces a new invocation CID.

### S16. Malformed authorization

- **Setup:** version skew between client and server encodings, or a
  truncated container.
- **Refusal:** `Malformed { detail }`.
- **Expected:**
  - "report this", with the build stamps of both sides when known.
  - The report carries `detail` and the container's size, but not its bytes
    (it holds signatures, not secrets, but there is no need).
- **Tests:** L2, L3.

### S17. Declined by the service

- **Setup:** an account waiting on an activation email (`recourse: Retry`),
  or a space the service stopped serving (`recourse: None`).
- **Refusal:** `Declined { recourse, reason }`.
- **Today:** `SYNC_UNAVAILABLE` 503 or `NOT_PROVISIONED` 403. Correct.
- **Expected:** unchanged codes. The screen shows the service's `reason`
  verbatim, marked as the service's words, and no chain, since nothing in
  the chain is wrong.
- **Tests:** L3 (`reason` kept).

### S18. The service could not decide

- **Setup:** the revocation registry or key store was unreachable on the
  server.
- **Refusal:** `AuthorizeError::Unavailable { detail }`.
- **Today:** `SYNC_UNAVAILABLE` 503. Correct; an existing test covers it.
- **Expected:** unchanged. No refusal screen; the journal records it. If it
  persists past the stall threshold, the proactive report offer from task 4
  applies.
- **Tests:** the existing L3 test.

### S19. Joining reports the wrong cause

- **Setup:** join a space with a valid, unexpired passlink while this
  browser's session grant has expired (S1's setup), or with the server's
  clock ahead (S4).
- **Refusal:** `Expired`, from a link that is not the passlink's.
- **Today:** `classify_authorization` (`tonk-worker/src/router/join.rs:1517`)
  turns any `Expired` into `PASSLINK_EXPIRED`, "This passlink expired. Ask
  for a new one." The person asks for a new link, gets one, and fails the
  same way. Similarly, `UnprovenSubject` becomes "This invite was issued
  to a different identity" (line 1521), whatever the cause. The FAB's link
  task then matches `/expired/` against the detail text
  (`tonk-core/assets/library/profile.yaml:8148`).
- **Expected:**
  - `PASSLINK_EXPIRED` only when the failing link is the passlink's own
    grant (matched by `locate`) or the signed passlink deadline
    (`join.rs:929`).
  - Otherwise the same codes and mark as sync: `CREDENTIAL_EXPIRED` with
    the failing link, and "renew session" when it is the session.
  - The UI decides from the code and the failing link, never from the text.
- **Tests:**
  - L3: a join with an expired session link is not `PASSLINK_EXPIRED`.
  - L3: a join with an expired passlink grant is.
  - L5: the link task no longer matches on text.

## Coverage the report must give an agent

For any scenario above, the report from "report this" (board G) must be
enough to rebuild the refusal in an L1 or L4 test without asking anyone:

- the refusal with every field;
- the `Presented` summary with full DIDs, commands, policies, windows and
  CIDs;
- the invocation's argument names, and allowlisted values;
- both clocks;
- the build stamps (`version.json`: build, commit, dialog);
- the journal window.

The test for this requirement is to take one generated report per scenario
and write the L1 test from it alone.
