# Bug triage

> **Out of date:** the `tonk account` commands (`login`, `logout`, `status`,
> `sync`, `devices`, `space`) and `tonk link` were removed from the CLI
> (#982, #1025). Journeys below that use them describe the old flow. For the
> current CLI, run `tonk help -g`.

A consolidated list of defects and behavioral contradictions raised by
source audits and running-product checks. Each entry identifies its evidence;
`B-07` is confirmed in the running local product. The list exists so
the product team can decide whether to fix, document as intended, or replace a
stale design contract before implementation work begins.

## Summary

Four findings remain after merging related observations: two high and two
medium; `B-02`, `B-07`, `B-08`, `B-09`, `B-10`, `B-11`, and `B-12` are fixed and kept for their history. `B-06` is gone with the
account service it described. The high findings share one theme: a
user-visible account transition can cross an irreversible authority or
durability boundary without a tested, monotonic recovery state. The medium findings make real service errors or
duplicate activation results ambiguous. Coverage gaps without a concrete wrong
behavior remain in the verification backlog rather than this file.

| ID | Title | Severity | Area | Decision needed | Issue |
| --- | --- | --- | --- | --- | --- |
| `B-01` | CLI login recovery does not span every account boundary | high | CLI account login | finish recovery contract | — |
| `B-02` | Duplicate-email account creation leaves an orphaned passkey | high | Browser account creation | fixed | — |
| `B-04` | Busy account pages leave navigation links operational | high | Browser account lifecycle | fix or require restart reconciliation | — |
| `B-03` | Browser account reads can hide service errors as JSON decoder errors | medium | Browser API/error UX | fix | — |
| `B-05` | Activation accepts concurrent duplicate submissions | medium | Activation page | fix | — |
| `B-07` | Renamed account retains an old founder membership in a space | medium | Account and space membership | fixed | — |
| `B-08` | Returning device cannot open a space with old branch facts | high | Space adoption and sync | fixed in source | — |
| `B-09` | A release resets a space's home and name | high | Space library upgrade | fixed in source | — |
| `B-10` | A page read before another device's change waits on the service, or fails offline | high | Space sync | fixed in source | — |
| `B-11` | A new space or an edit stays on the device that made it until the next edit | high | Space sync | fixed in source | — |
| `B-12` | A note open in two tabs loses words typed in one of them | high | Notes | fixed in source | — |

## High

### B-01: CLI login recovery does not span every account boundary

- **Where the user meets it:** `tonk account login`, after the browser has
  registered/authorized the CLI but before the native process has finished
  persisting and hydrating the account.
- **What happens / what was expected:** The first implementation slice now
  checkpoints the exact callback generation before writing local grant, root,
  or provider projections, and retries converge from both `Activating` and
  `Active`. Two boundaries remain outside that monotonic transition. The
  browser registers the waiting device before callback delivery, but a dead CLI
  listener has no replay token or acknowledgement protocol. At the other end,
  hydration and the CLI's account-registry projection settle after the session
  lock is released, so concurrent logout can invalidate the generation while
  stale login work is still finishing.
- **Reproduce:** Add deterministic fault exits immediately after browser device
  registration and after each native write. Start login, approve it, terminate
  at the fault, then run `tonk account status`, `account login`, `account
  devices`, and `account logout` in fresh processes. Record duplicate/stale
  attachments, partial local records, and whether any command can safely finish
  or clean up the original generation.
- **Why (from the code):**
  [`account_session.rs`](../../rust/tonk-cli/src/account_session.rs) owns exact
  staging/finalization and cross-process transition locking.
  [`account.rs`](../../rust/tonk-cli/src/account.rs) deliberately hydrates only
  after Active so a slow remote cannot hold the exclusive transition lock.
  [`tonk.rs`](../../rust/tonk-cli/src/bin/tonk.rs) writes the outer account
  registry only after the library link returns. The browser-side registration
  and callback form submission remain separate operations in
  [historical `ui_account_settings.rs`](https://github.com/tonk-labs/tonk/blob/95fea7462/rust/tonk-workspace/src/ui_account_settings.rs). Existing
  [historical `account_interrupt.rs`](https://github.com/tonk-labs/tonk/blob/b7b4ecca7d519eadd4342d164cc79a30f3e122b2/rust/tonk-cli/tests/account_interrupt.rs)
  correctly pins fresh restart before approval, when nothing is yet durable.
- **Severity:** `high`. A common account authorization can commit remote or
  local authority and leave the user without a proved recovery or cleanup path.
- **Decision needed:** `finish recovery contract`. Add a browser/service
  acknowledgement or replay protocol for registration-before-callback, and a
  settlement seam that atomically revalidates the Active generation while
  committing the outer registry projection. Cover both with deterministic
  barriers rather than timing-based process kills.
- **Raised by:** [account lifecycle](accounts/lifecycle.md#open-questions-and-verification),
  [browser/CLI handoff](accounts/browser-cli-handoff.md#open-questions-and-verification),
  [state model](foundations/state-model.md#open-questions-and-verification).
- **Status:** Partially implemented, not yet verified. The first recovery slice
  now stages the exact callback generation before compatibility writes, resumes
  `Activating` and post-promotion `Active` state without another browser
  ceremony, rejects contradictory active-plus-pending state, and clears legacy
  `Waiting` state on logout. Pre-callback remote registration, per-write fault
  injection, and concurrent login/logout settlement remain open.

### B-02: Duplicate-email account creation leaves an orphaned passkey

- **Where the user meets it:** A fresh browser chooses Create and enters an
  email that already owns a Tonk account.
- **What happens / what was expected:** Current behavior creates a WebAuthn
  credential before the account service reports the duplicate email. Retrying
  with another address creates a second credential. The current E2E test calls
  the first one an orphan and asserts credential counts of one then two. A
  completed earlier plan and regression described code-authenticated preflight
  before WebAuthn, yielding zero then one credential while retaining
  enumeration resistance. The two contracts cannot both be intentional.
- **Reproduce:** In one browser/authenticator, create an account for
  `existing@example.test`. Open a fresh profile, attempt Create with that email,
  inspect authenticator credential count, then retry with an available email and
  count again. Reload between attempts and inspect local root/profile state.
- **Why (from the code):** The submit path starts root/passkey creation before
  `complete_remote("/accounts", ...)` at
  [historical `ui_account_settings.rs`](https://github.com/tonk-labs/tonk/blob/95fea7462/rust/tonk-workspace/src/ui_account_settings.rs). The real-browser
  test deliberately expects the orphan at
  [`account_flow.rs:590-660`](../../rust/tonk-ui/src/account_flow.rs). The
  completed opposite contract remains at
  [`plan/account-creation-preflight.md:1-51`](../../plan/account-creation-preflight.md).
- **Severity:** `high`. A common recoverable input conflict performs an
  irreversible external passkey action that the user did not need, and current
  code/test contradict a previously completed hot-path invariant.
- **Decision needed:** the product call is made — zero credentials on a
  conflict — but only the registration dialog implements it. The address
  decides which ceremony runs there, so a known address offers sign-in without
  touching the authenticator. Enumeration resistance is kept by answering from
  one `EmailStatus` fact that also names `invalid` and `unavailable`, rather
  than by a separate code-authenticated preflight; the stale plan is retired
  with the code ceremony it described.
- **Raised by:** [account lifecycle](accounts/lifecycle.md#edge-cases),
  [journey `ACCT-B03`](journey-catalog.md#accounts-browser-lifecycle).
- **Status:** Fixed. `it_offers_sign_in_for_a_taken_address_without_minting`
  asserts a credential count of zero. The account panel's Create / Log in fork
  is gone: one "add an account" button raises the same dialog, so there is no
  longer a place to answer the question wrongly.

### B-04: Busy account pages leave navigation links operational

- **Where the user meets it:** Any slow account create, login, handoff,
  revocation, or deletion transition while the header/home link or another
  anchor remains visible.
- **What happens / what was expected:** Busy state disables buttons and inputs,
  but anchors receive only `aria-disabled="true"` and `tabindex="-1"`.
  `aria-disabled` does not prevent pointer activation, and no CSS or click guard
  blocks it. Navigation destroys the custom element and its asynchronous task
  after passkey/local/remote stages may already have committed. The user can
  therefore turn a normal slow hot path into an unlabelled partial account
  state.
- **Reproduce:** Delay the remote response after passkey/root or after remote
  account acceptance. Submit Create, then click the Tonk/home anchor while the
  button says it is working. Reload settings and inspect credential count,
  selected profile, root, provider attachment, remote account/device, and
  customer state. Repeat at login, handoff, revoke, and delete checkpoints.
- **Why (from the code):**
  [historical `ui_account_settings.rs`](https://github.com/tonk-labs/tonk/blob/95fea7462/rust/tonk-workspace/src/ui_account_settings.rs) disables buttons and
  inputs but only annotates anchors; account submit launches asynchronous work
  at [historical `ui_account_settings.rs`](https://github.com/tonk-labs/tonk/blob/95fea7462/rust/tonk-workspace/src/ui_account_settings.rs). The older
  account-preflight audit explicitly records that top-level navigation destroys
  the task at
  [`plan/account-creation-preflight.md:80-96`](../../plan/account-creation-preflight.md).
- **Severity:** `high`. A common pointer action during a common slow transition
  can leave authority or identity partially committed without a visible result.
- **Decision needed:** `fix or require restart reconciliation`. Prevent pointer
  and keyboard navigation while cancellation is unsafe, or make every stage
  durably restart-reconciled and label navigation as leaving work in progress.
  The safest design may combine both.
- **Raised by:** [account lifecycle](accounts/lifecycle.md#cancel-and-interrupt),
  [failure checkpoints](cross-cutting/failure-and-recovery.md#account-fault-checkpoints).
- **Status:** Not run. Source-audit finding at `a3f8670b1`.

### B-08: Returning device cannot open a space with old branch facts

- **Where the user meets it:** Opening an account-listed space on staging after
  a worker update; the page stays on “downloading” through reloads.
- **Observed evidence:** On 2026-09-23, the affected space's repository response
  had a configured `origin` remote but only a `meta` branch. Its profile
  directory on `main-2` had `main` and its upstream under
  `xyz.tonk.branch/origin`, with no matching `/replica` branch. The worker
  logged `SKIPPED: no route match for rest="/"` and never selected the space's
  `main` branch for sync.
- **Root cause:** The directory reader switched to `/replica` without reading
  existing `/origin` branch and tracking facts. The branch entity derivation
  also changed, so the old upstream link cannot be reconstructed by renaming
  one attribute alone.
- **Severity:** `high`. An existing space is inaccessible on this device until
  its mount configuration is repaired; the evidence does not show lost remote
  data.
- **Resolution:** Read the old directory branch and tracking facts when no
  current branch set exists, reconcile them into current local metadata, and
  pull content before the page stamps its route. Preserve the old facts.
- **Raised by:** `UI-04` (open a space route), `SPACE-11` (account directory).
- **Status:** Fixed in source. A schema test restores `main → origin/main` from
  old facts, and a service-worker test verifies the repaired branch enters the
  sync sweep; both passed locally. A deployed staging build and reopening the
  affected space remain unverified.

### B-09: A release resets a space's home and name

- **Where the user meets it:** Opening a space after the browser picks up a
  release whose standard library (`core.yaml`) differs from the one the space
  was seeded with. A space whose home an agent built opens on the blank
  canvas, and the space can lose its name. Every member sees the same, and
  rolling the release back does not bring the home back.
- **Observed evidence:** On 2026-09-30, production moved from `561b4b7` to
  `503a5d6` and then to v0.6.16 (`a578abb`), each with a different
  `core.yaml`. Spaces opened after the update rendered blank, and production
  was rolled back to `561b4b7`.
- **Root cause:** On mount, the worker withdrew everything the space's last
  library install had asserted and evaluated the whole new library over the
  space. The library's `name!: id:tonk/space` → `tonk:blank` is a
  single-valued replace, so evaluating it again superseded the home an agent
  had pointed at its app. The space's first install also carried its name,
  which the upgrade withdrew and nothing asserted again. A commit records
  only what it changes, so an install omits the definitions it carried over
  unchanged and the next upgrade cannot withdraw them: a concept keeps a
  field a later release renamed and then matches nothing, an app's `/` route
  can lose to the library's, and rolling a release back fails to analyze.
- **Severity:** `high`. The upgrade writes to the space's content branch, so
  the damage syncs to every member and outlives the release that caused it.
- **Resolution:** An upgrade is an uninstall followed by an install, in
  staged commits behind one publish: the first reverts everything the
  running install asserted, the second asserts the new library, and the
  third records the install. With nothing of the old library live, the
  install commit holds all of the new one, so the next upgrade reverts that
  one commit. What a space may change ships as `seed/route` and `seed/name`
  commands, whose rules write a route or the home only where the space has
  not, so an upgrade never writes over the space's choice. A new space's
  name rides the record commit, and installs are recorded as `seed/install`,
  which releases before this one do not read, so a device still running one
  leaves an upgraded space alone instead of moving it back. Spaces installed
  before this revert every install they recorded, once. A space an earlier
  release already damaged is not repaired: retracting a replaced value does
  not bring back the one it replaced.
- **Raised by:** the 2026-09-30 production incident; `UI-04` (open a space
  home), `SPACE-09` (set home concepts).
- **Status:** Fixed in source. `seed_upgrade_tests` in
  [`repository.rs`](../../rust/tonk-worker/src/router/repository.rs) seed
  spaces the way creation does now and the way it did before, with
  production's `core.yaml` from `561b4b7`, build an app in them, and
  upgrade and roll back; the reproductions fail on the previous upgrade and
  pass with the fix, and an upgraded space holds what a fresh install holds.
  Damaged production spaces need manual recovery. The profile library's
  reconcile is unchanged.

### B-10: A page read before another device's change waits on the service, or fails offline

- **Where the user meets it:** Opening a page of a space that this device has
  shown before, after another device changed the space and this device
  synced while showing something else. On a slow link the page takes many
  seconds; offline it shows "This page could not be loaded." Tracked in the
  team space as `BUG-213`.
- **Observed evidence:** Two browser profiles against the local access
  service, with every connection to it delayed to 600 ms round trips. Device
  B reads a page of 200 notes, then sits on the space's home while device A
  adds 200 notes and the pull lands. B then opens the notes page with a cold
  service worker: 11.8 s, with 518 KB fetched over 7 connections before the
  notes show. With the service refusing connections the page does not load.
- **Root cause:** A space is a partial replica, and a sync pulled it by
  reference: the head moved to the other device's and nothing was
  downloaded. Every leaf the other device had changed was then missing from
  this device's store, including leaves it had held before the pull. A page
  left open hides this, because its subscriptions query again after the head
  moves and fetch what they miss. A page that is not open has no
  subscription, so its next load, or the next edit under it, fetches from
  the service.
- **Severity:** `high`. A space the device has already shown stops working
  offline, and nothing the person did explains why.
- **Resolution:** A space's sync pulls with dialog's
  `Download::QueriedRanges`: before the head moves, the pull fetches what
  changed in the key ranges this device holds, and nothing it never read. In
  the same run the load takes 5.8 s with 6.8 KB fetched, and 6.6 s offline.
  Not covered: a space this device syncs but has never read holds nothing,
  so its first load still fetches; a first write to a key the device only
  read fetches once; values and blobs stored outside the tree are not
  brought along.
- **Raised by:** a report of slow and failing loads on tonk.network under
  emulated 3G; `UI-02` (returning and offline boot), `SYNC-03` (pull).
- **Status:** Fixed in source.
  `held_sync_tests::it_reads_a_synced_space_without_the_service` in
  [`sync.rs`](../../rust/tonk-worker/src/router/sync.rs) has a member read a
  space, the founder change it and both sync, and counts the member's
  requests to the service on its next read: none with the fix, eight when
  the sync pulls by reference. Not run against production.

### B-11: A new space or an edit stays on the device that made it until the next edit

- **Where the user meets it:** Making a space, or editing one and closing the
  app before the edit was sent. Another device does not get it, and nothing
  on the first device says so. The next edit sends everything.
- **Root cause:** The drain leaves a watched space to its watch, and a watch
  tells only of what others changed. What this device had to send went by a
  mark that a commit makes. A space just connected has no such mark, and the
  mark of an edit ends with its worker.
- **Severity:** `high`. The only copy of someone's work is on one device while
  the app looks synced.
- **Resolution:** The drain asks what a watched space holds unsent. A head the
  service refuses for good is not sent again until it changes, the space is
  joined anew or provisioned, or ten minutes have passed. A space that was
  just sent is not synced a second time.
- **Raised by:** reading the drain while trying Tonk on a newer Dialog;
  `SYNC-02` (push).
- **Status:** Fixed in source. The tests of
  [`still_sent.rs`](../../rust/tonk-worker/src/router/still_sent.rs) run a
  worker against the local access service and look at what the service holds.
  Not run against production.

### B-12: A note open in two tabs loses words typed in one of them

- **Where the user meets it:** The same note open in two tabs of one browser,
  while typing in one of them.
- **Root cause:** An editor told of a text that came from elsewhere reported
  it as an edit of its own. The second tab so wrote every edit of the first
  back under a newer version, over the words typed there meanwhile.
- **Severity:** `high`. Typed words are gone.
- **Resolution:** A text the host writes into the editor is not reported as an
  edit. Typing after it is, and so is taking it back.
- **Raised by:** trying a note in two tabs.
- **Status:** Fixed in source.
  [`outside-write.test.ts`](../../rust/tonk-prose/src-js/editor/outside-write.test.ts)
  drives the editor. No committed test drives two tabs. Typing in both tabs at
  the same time still loses words: an edit that is not saved yet is dropped,
  not merged, where a text comes from the other tab.

## Medium

### B-03: Browser account reads can hide service errors as JSON decoder errors

- **Where the user meets it:** Initial settings load, customer-status load,
  root/account status load, or another account read when the local worker
  returns a non-success error envelope or non-JSON body.
- **What happens / what was expected:** Several reads deserialize the success
  type without checking HTTP status. A valid error envelope is not a valid
  `AccountStatus`/`RootStatus`, so the user can receive a generic local API JSON
  decode message instead of the worker's curated error code/message and next
  action.
- **Reproduce:** Make `/api/account`, `/api/customer`, `/api/identity/root`, and
  `/api/identify` return representative 401/403/409/500 envelopes and one
  malformed body. Load settings and record the visible errors. Compare with a
  write helper that branches on status first.
- **Why (from the code):**
  [`api.rs:420-442`](../../rust/tonk-ui/src/api.rs) and
  [`api.rs:501-521`](../../rust/tonk-ui/src/api.rs) call `response.json()`
  directly. The conversion at [`api.rs:31-36`](../../rust/tonk-ui/src/api.rs)
  wraps decoder text as `Error from local API`, while
  [`error.rs:5-23`](../../rust/tonk-ui/src/error.rs) has distinct curated account
  and structured sync variants that these paths cannot reach.
- **Severity:** `medium`. The operation is recoverable, but error UX becomes
  least informative precisely on account hot-path failures and can hide
  revoked/suspended/malformed distinctions.
- **Decision needed:** `fix`. Centralize status-first success/error decoding and
  table-test every response class before adding more endpoint-specific branches.
- **Raised by:** [failure and recovery](cross-cutting/failure-and-recovery.md#browser-response-contract),
  [journeys `ACCT-B11` and `ACCT-B12`](journey-catalog.md#accounts-browser-lifecycle).
- **Status:** Not run. Source-audit finding at `a3f8670b1`.

### B-05: Activation accepts concurrent duplicate submissions

- **Where the user meets it:** `/activate?ucan=...`, by double-clicking Accept
  and activate or activating again before the first request returns.
- **What happens / what was expected:** Each click spawns an independent request.
  The button is not disabled and there is no in-flight guard. Two responses can
  race; for a one-use invocation, a success and later unauthorized/expired
  answer can produce a confusing final combination of done panel and error.
  Activation should be one monotonic interaction.
- **Reproduce:** Delay `/ucan/`, double-click Accept, and count requests. Return
  success for the first and Unauthorized for the second in both response
  orders. Record the visible panel/error, customer status, receipt reports, and
  behavior after reload.
- **Why (from the code):** The button is an ordinary enabled element at
  [`activate.html:11-19`](../../rust/tonk-ui/src/activate.html). Its handler at
  [`activate.rs:127-193`](../../rust/tonk-ui/src/activate.rs) starts a new local
  task per click and never disables the button or rejects a second invocation.
- **Severity:** `medium`. Activation likely commits once, but the result and
  recovery can be contradictory on a critical onboarding step.
- **Decision needed:** `fix`. Disable/guard immediately, make success terminal,
  and treat already-activated replay as an idempotent success where the service
  contract permits.
- **Raised by:** [browser runtime](ui/routing-and-runtime.md#edge-cases),
  [journey `ACCT-B04`](journey-catalog.md#accounts-browser-lifecycle).
- **Status:** Not run. Source-audit finding at `a3f8670b1`.

### B-07: Renamed account retains an old founder membership in a space

- **Where the user meets it:** FABB → Share → members, after changing their
  display name to `jack`.
- **What happens / what was expected:** The roster still shows `tidy-badger`
  as owner. It should resolve the user's membership to the current account
  and show the saved name without creating a duplicate or losing their role.
- **Observed evidence:** Read-only queries against the user's local running
  product on 2026-09-07 returned HTTP 200 and showed:
  - Profile display-name: `jack`.
  - Account display-name: `jack`.
  - Space membership/name records: both `jack` and `tidy-badger`.
  - The complete membership/name + member + role query returned only
    `tidy-badger`, with role `tonk:founder`. Its member DID did not equal
    the active account display-name record's subject.
  The rename persisted; the new name and the old founder roster entry are
  attached to different membership records. These reads did not change data.
- **Fresh reproduction:** In the service-worker test runtime, create a space
  without a passkey root, persist the root, rotate onboarding custody, and
  project the saved name. Before the fix, the complete founder membership
  still named the onboarding account while `jack` was attached to a separate
  root-keyed name row. `it_rotates_the_created_space_founder_roster` failed at
  `founder must name the current account`.
- **Root cause:**
  [`rotation.rs`](../../rust/tonk-worker/src/router/rotation.rs) migrated the
  full membership/name/role/provenance bundle for joined spaces, but omitted
  that step for created spaces. Authority and custody rotated successfully,
  then the onboarding secret was retired with the founder roster untouched.
  [`profile_name.rs`](../../rust/tonk-worker/src/router/profile_name.rs) could
  only write the account name and clean up a device-keyed name; the old member
  was an onboarding account, not the device.
- **Severity:** `medium`. Saved account names and the visible owner identity
  disagree. No loss of access or incorrect permission grant was demonstrated.
- **Resolution:** Created-space rotation now migrates the complete roster
  before resealing custody and retiring onboarding. Normal account-name
  projection also repairs already-rotated founder bundles using the retained
  old account-to-device grant and the current direct space-to-account grant.
  It preserves existing account stamps, unrelated members and authority, and
  commits through the reactor so the roster updates and the space queues for
  sync. A current name does not bypass membership repair; repeated repair is
  a no-op. Missing identity evidence leaves the old row untouched.
- **Raised by:** [Share-menu presentation](spaces/lifecycle-and-collaboration.md#share-menu-presentation-decision),
  `COLLAB-05`.
- **Status:** Fixed in source based on `8c9ff1de2` plus this working-tree
  change. Fresh-transition and retired-key fixtures failed before the fix and
  pass in the service-worker runtime. The retired-key test uses the FABB's
  actual full roster query and checks live delivery, repeat no-op, unrelated
  member preservation, and a local replica-branch pull. Local branch replication
  is not a hosted two-device check. Reopening the user's original affected
  popup on a rebuilt worker and hosted peer convergence remain unrun; the
  user's existing browser storage has not been modified by this investigation.

## Not triaged as defects yet

- Zero focused tests in `activate.rs` and `custody_relay.rs` are coverage gaps.
  They become defects only when an
  observable mismatch is reproduced.
- Best-effort activation receipt reporting and best-effort provider detach on
  logout are current explicit contracts. Their recovery still needs tests, but
  the best-effort choice itself needs a product decision before being called a
  bug.
- Customer suspension, malformed local session, and service-worker update
  behavior remain unverified rather than known-wrong.
