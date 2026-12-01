# Gooey parity audit and task list

Status: Partial implementation on stacked PR #1379 over #1378. The tested changes table records runtime evidence and the remaining acceptance for each implemented slice.
Audited: 2026-11-26. Priorities and sequencing below are proposed.

The task list separates cosmetic changes, bounded UI/template integration and
significant noncosmetic work. The latter has its own section: link lifecycle,
guest-space adoption, agent state/access flows and desktop restructuring must
not be bundled into a CSS/HTML refresh. Several differences are intentional
changes in Tonk main and need reconciliation rather than an automatic rollback.

## Baseline and limits

- Design source: [Gooey main at 564250d](https://github.com/tonk-labs/gooey/tree/564250d),
  pulled locally into `/Users/goblin/Workspace/gooey` with a clean working tree.
- Implementation source: [Tonk origin/main at 80b31e3c9](https://github.com/tonk-labs/tonk/tree/80b31e3c902a922063f2a01b4668d0782e9d75b2).
  At audit time, checked-out `rust/`, `desktop/`, `mcp/` and `DESIGN.md` had no
  diff from that baseline. Existing local plan changes were preserved.
- This is a source-level audit across all six decided Gooey surfaces, including
  their current specifications, representative implementation paths, and tests.
  It is not a claim that every rendered state has been exercised. Visual,
  assistive-technology, device and external-host checks remain in V01–V04.
- No active Tonk space is bound to this checkout. This task list is a repository
  plan, not a synced space claim. The audit itself changed no product code or
  external issues; subsequent local implementation is recorded below.
- In Gooey, the root README distinguishes decided surfaces from exploration.
  `in-browser/HISTORY.md` is a dated history of browser design changes; older
  entries can be superseded. Current specs and code must be read alongside it.
- Historical Tonk plans 005 describe earlier designs. Their old grids, overlays
  and Discover requirements are not revived by this audit.

Evidence links below point to files; the named methods/selectors identify the
specific implementation. Read them at the pinned revisions above if main moves.

## First implementation slice — 2026-11-26

Worktree: `/private/tmp/tonk-gooey-ui`, branch `feat/gooey-ui-parity`, based on
`origin/main` at `80b31e3c9`. The original checkout's local changes stay there.

- **H09 cosmetic slice implemented:** refreshed the vendored hub CSS to Gooey
  `564250d`, retaining the local checkbox selector fix; changed `copy link` to
  `copy address`, removed redundant empty-link and `by you` wording, used commas
  in link metadata, and gave destructive confirmations ring buttons with
  `keep space` / `stay in space` safe answers. Semantic roles and agent-link
  capabilities still belong to D05/H06.
- **H02 UI implemented; host acceptance pending:** one disclosure button per
  row, separate `open` link with arrow and descriptive accessible name, and
  repeat-safe Escape handling through inline forms. Updated view-address copying
  to use the new link. The anchor requests `_blank`/`noopener`; Tonk's existing
  `open_same_origin` broker does not preserve `rel` and can navigate the hub when
  a popup is blocked. Strict opener isolation and the popup-blocked outcome need
  a separate host change and real host acceptance before H02 is checked off.
- **H08 bounded slice implemented:** unused numbered copy names within the
  field's length limit, local duplicate-name validation, delayed `duplicating`
  feedback, retry preserving input, `open=false`, and a success receipt followed
  by expanding the new row through the existing `made` path. Existing alphabetical
  and pinned sorting remains. Default passlink creation/focus is still best effort;
  permissions, data-copy semantics and undo require H05/H07 and integrated checks.

Validation:

- `node --test rust/tonk-ui/tests/library-elements.test.mjs rust/tonk-ui/tests/hub-form-recovery.test.mjs`:
  **33 passed**, including duplicate naming, failure/retry and no-navigation
  cases. The method syntax check now scans consecutive methods instead of
  skipping alternate methods.
- `XDG_CACHE_HOME=/private/tmp/tonk-gooey-nix-cache nix develop . -c cargo test -p tonk-worker --test standard_library --no-default-features`:
  **69 passed**, including profile-library lowering and updated source contracts.
- A temporary headless Chrome fixture loaded the actual row template, CSS and
  element methods. It passed Enter/Space, one open panel, inert closed content,
  the separate new-tab anchor, duplicate name/selection, held-Escape handling,
  and no page overflow in light/dark at 1200, 375 and 320px. Phone screenshots
  were reviewed. This fixture supplies static rows; it does not exercise Tonk's
  guest/host bridge or a live account, link service or copy operation.
- Rust formatting and `git diff --check` passed. Existing account-flow scenarios
  were updated for disclosure markup and duplication staying in the hub, but the
  packaged application account-flow suite was **not run**.

No deployed application or email was changed.

## Cosmetic commits — 2026-11-26

The user requested each of H09, C01 and E01 as its own commit on this worktree.

- **H09:** `db3e9d022`, hub wording/action styling plus the earlier H02/H08 local
  interactions. Validation is recorded above.
- **C01:** `40f6ed0f0`, implemented the Gooey `564250d` default stylesheet: grayscale light/dark
  tokens, Gestalte headings, Charter prose, system UI text, square controls and
  native scrollbars. The existing per-space synthetic base now carries a styling
  marker. The runtime adds the theme only to those frames, before authored
  styles. Profile/Hub injection is unchanged; a nested guest receives the base
  app CSS separately, avoiding propagation of the parent's space theme or skin.
  Local CSS adaptations undo the legacy page/card defaults and apply prose
  hooks directly to the editor host, whose shadow defaults otherwise win.
  `cargo check -p tonk-portal --target wasm32-unknown-unknown --no-default-features`
  passed in Nix; five existing style-boundary Node tests and two new headless
  Chrome checks passed. Those browser checks use the actual injection script,
  Web Awesome controls and prose editor, test both modes and a 375px viewport,
  verify an author skin wins, and simulate nested CSS reinjection. Phone captures
  were reviewed. The Wasm/data bridge remains a stand-in in the browser fixture.
  Run them from `tests/e2e/hosted-agent` with
  `TONK_E2E_CHANNEL=chrome npm run test:space-theme`.
- **E01:** the activation email has its own 480px table-based task card, 12px
  corners, a ruled heading, normal body face, an inline 44px action and matching
  plain text. No remote logo, decorative disc or duplicate/raw URL in HTML.
  Fonts have inline fallbacks and Outlook conditional rules; the layout remains
  usable when head styles are removed. The button names the actual destination
  host (including staging); it still opens the existing explicit activation and
  terms page. Sender, URL generation and invitation-email presentation are
  unchanged. E02's personalized address and configured TTL are intentionally
  absent rather than copied from prototype sample values.
  Six focused email Rust tests passed (escaping, long links, one action, plain
  text and invitation regressions). The access service and portal both passed
  a Wasm build check. Local Chrome previews at 800/375/320px passed overflow,
  intact URL and action-height checks with fonts present and with head styles
  stripped; phone captures were reviewed. No real mail was sent, and Gmail/
  Outlook client acceptance remains V04.

C01's loading boundary is now implemented with a small addition to the existing
injection path; no guest pipeline rewrite was needed. S01 remains open for full
packaged nested-view acceptance and removal of unnecessary legacy chrome CSS.
Next bounded work is H01 (persistent agent setup), E02 (email address/TTL
bindings), and I08 (timeout reconciliation). Significant rewrite tasks stay separate.

## Follow-up decisions — 2026-11-30

- Use read, write and share as the access roles. Use share for the existing sharing capability. The mechanics of reducing or revoking access remain open.
- Agent edits take effect immediately on main. Defer per-chat drafts and save-on-main until branch support is ready.

- Preserve 12-word recovery without an email address. A packaged Chrome test created a recovery phrase and used it to sign in from a fresh browser.
- New remotely shared spaces should automatically receive a non-expiring write passlink. Local-only creation is outside that requirement.
- Each minted view URL must have its own revocation identity. Removing one must leave separately minted URLs for the same view usable. Opening a view link alone grants no write access.
- Giving an agent a passlink should join it directly within the authority conveyed by the link and show a receipt with Leave. Signed-out access must be scoped to the chat.
- ChatGPT is the first acceptance host for signed-out guest joins. Its tool calls can carry an anonymized conversation identifier in `_meta["openai/session"]`. The MCP transport session is distinct. End-to-end acceptance requires granting a space in one real chat, proving a second chat cannot read or write it, and showing Leave drops the first chat's access. Host authentication and chat correlation are separate requirements. See the [ChatGPT tool metadata reference](https://developers.openai.com/plugins/reference) and [MCP client authentication guidance](https://developers.openai.com/plugins/build/auth).
- Defer choosing a desktop destination for saved chats and address-book entries. The desktop migration that would displace those records remains open.

## Tested changes on the stacked PR

| Audit item | Evidence | Remaining acceptance |
|---|---|---|
| H01 | Packaged Chrome exercised setup, reload, two simultaneous connections, removal of one, and removal of the last connection followed by another reload. | Account and connections overview cards. |
| H02 | Packaged Chrome opened a space in a new tab, verified a null opener and preserved the expanded hub row. It also tested cancellation when a popup is blocked. | The broader input, screen reader and viewport matrix is tracked by V01. |
| A02 | Packaged Chrome set up a recovery phrase and recovered the account in a fresh browser. | The chosen email-free, 12-word behavior differs from Gooey. |
| A03 | The real approval handler now opens the passkey from the space selector. An executable handler test covers duplicate submission while pending and retry after cancellation. | Independent browser evidence for all access tiers and delayed server responses. |
| I08 | All 23 hosted relay browser tests passed, including explicit failure, silence, retry, late size, fullscreen, docked and fallback. The 15-second limit starts when the guest runtime is mounted. | External MCP hosts and assistive technology. |
| H05 | A Wasm browser test minted a designated default and ordinary link, reset the default and found exactly one designated replacement. Packaged Chrome then created a remotely shared space from the hub, observed its automatic default, made and removed an ordinary link, and reset the default. | All remote creation entry points, durable bearer custody and concurrent mint/retry acceptance. |
| H08 | Duplicate names are numbered. Rename rejects empty and locally colliding names and retains the input for correction. | Read-only duplication, full copy contents, membership and link handling, and undo. |
| I04 | A Chrome relay test verified one receipt and one host context update from a confirmed content-tree change. | Real external host and end-to-end command/inverse cases. |
| I01 | A real native access service accepted an authenticated agent's passlink, permitted a write, applied Leave and refused the next write. A separate Chrome card test clicked Leave and verified the receipt and control state. | Actual ChatGPT guest isolation (I02), actual ChatGPT card, expired and revoked links across hosts. |
| I02 | The native access service accepted a write from an account-free guest and refused a read-only guest's push. Two redemptions generated distinct guest keys. The 23-test OAuth suite checked the guest connection's resource, expiry, code reuse and separation from the signed-in MCP resource. Chrome exercised the guest's join receipt and single-call Leave. The deployed PR preview passed the two-connection, two-chat MCP regression. | Actual ChatGPT tool calls from two chats, host rendering and browser fallback. See the guest endpoint below. |
| S01 | Two Chrome theme tests covered native controls, Web Awesome, prose, both schemes and author skins. Packaged Chrome then verified the hub excludes the space stylesheet and the actual nested space frame installs it and renders Gestalte headings. | Wider platform matrix in V01–V03. |
| A05 | Four packaged Chrome tests covered activation styling, declining activation, single submission while pending, and retrying a cancelled passkey on the committed address. | Activation personalization and complete expired/resend acceptance. |
| D05 | Passlink creation exposes read, write and share, explains member/link management and preserves the existing wire role. | Reduction and revocation across all grant sources. |
| D01 | The repository design guide routes each surface to its pinned Gooey source and records product exceptions. | Gooey's separate handoff manifest remains D03. |
| E02, V04 | Seven native email tests, Wasm compilation and three Chrome image comparisons. | Mail clients and the external website. |

The full 242-test UI JavaScript run passed. The subsequently added hub rename regression also passed in the focused 23-test library suite. These checks do not provide an app-wide screenshot comparison. Unchecked requirements below remain open unless a specific tested portion is identified above.

## I02 guest endpoint and acceptance

The guest connector uses `/mcp/guest` on the access-service origin. Its OAuth
authorization-code flow uses PKCE and dynamic client registration. Connecting
creates an empty credential without a Tonk account or passkey. ChatGPT holds
that credential. The regular `/mcp` endpoint continues to serve account agents.

Every guest tool call requires a valid connection credential and a nonempty
`_meta["openai/session"]`. The Worker derives a private Durable Object name
from both. The same connector can serve two chats, and another installation
can supply the same chat identifier without reaching the first one's grants.
A join exchanges a passlink for fresh read or read/write delegation chains,
checks a pull against the space, then stores the guest key and chains in that
chat's object. Leave deletes that entry. Reads pull before answering and
writes report success after the remote push. A reconnect with a fresh
credential needs a fresh join. The initial guest connection lifetime is
24 hours. No new Cloudflare subscription or certificate management is involved.

The full-stack regression is `tests/e2e/hosted-agent/guest.test.mjs`.
It signs up an isolated test owner in the built app, sets up two guest OAuth
connections, submits separate chat identifiers, and exercises read, write
and Leave. This harness supplies the chat metadata itself. Real ChatGPT
acceptance requires the host to supply it on both model and card calls.

On November 30 the deployed preview passed this regression after enabling
public fetch routing on the MCP Worker. Before the fix the access service
recognized the issued guest token, but the host returned 401. After the fix
the same scenario joined, queried and wrote successfully. Calls from a
second chat, calls without chat metadata, and a separate OAuth connection
reusing the first chat identifier all failed to read or write. An independent
read-only join could query after the first chat left and could never write.
The native join suite passed all 14 cases, including reading a committed
note with a separately redeemed read-only grant. The card, relay and
space-theme browser suites passed all 39 tests. The complete hosted-agent suite
then passed all 18 tests against the PR preview, including signed-in approval,
concurrent writes, view rendering, revocation, and another guest isolation run.

## H01 persistent setup verification — 2026-11-30

The hub keeps its setup prompt and troubleshooting available after onboarding. Two account-flow tests passed in isolated Chrome against the packaged web app (build `495965b85d4ddcd5`) with the local access service. The first-use test covered the starter on desktop and mobile. The connection test confirmed one CLI connection, opened setup before and after reload, removed the last connection through Settings, then reopened setup before and after another reload. It also checked Escape focus restoration, backend revocation acknowledgements, and refusal of the removed CLI connection. A subsequent packaged run with Chrome and ChromeDriver 153 and the localhost fixture passed both connection tests in 24 seconds. It opened setup with two confirmed connection groups, reloaded and reopened setup, removed one group, and reloaded and reopened setup again. The other test repeated the last-connection case. Actual ChatGPT remains a separate acceptance check under I02.

## Activation email comparison — 2026-11-30

Both first send and resend pass the token lifetime into the renderer. The preheader, HTML and plain text use the recipient address. Seven native email tests passed and the access service compiled for Wasm. The sample recipient and 24-hour configuration matched Gooey's HTML from the html element onward after substituting the actual activation and deployed font URLs. Plain text matched with the activation URL substituted and the fixture's final newline omitted. The regression test records both SHA-256 digests.

Chrome rendered the verified markup and the pinned mock with each one's own font files, at device scale 1 and a height of 650px. The pixel comparison found zero differing RGB pixels at widths of 320, 375 and 800px. This covers the sample activation message in that renderer. Gmail and Outlook rendering remain open under V04.

## Coverage at the original audit baseline

| Surface | Gooey source | Main implementation inspected | Result |
| --- | --- | --- | --- |
| Shared rules | Root README, `tonk-look.css` | `DESIGN.md`, shared styles, guest CSS injection | Guide is stale; space theme is not isolated from old app styling |
| Browser hub | `in-browser/HUB.md`, `screens/hub.html`, `screens/start.html`, hub tests | `profile.yaml` hub, settings, space/link actions; Node tests | Earlier port exists; latest structure and several lifecycle behaviors are missing |
| Browser task pages | `in-browser/PAGES.md`, task-page prototype | Registration, activation, device/agent approval, walls, account-flow tests | Much is present; adoption is missing; some differences are deliberate |
| In-agent | `in-agent/README.md`, card CSS and prototype flows | Hosted join, access, MCP, cards, proposals, relay and tests | Rendering foundation exists; joins, undo, view receipts and chat branches diverge |
| Desktop | `desktop/README.md`, window/view prototypes | App/window composition, overview, share, create, account and sync views | Still largely the earlier native/sidebar/chat design |
| Default space theme | `default/README.md`, `default.css` | `styles.css`, guest asset injection and theme propagation | Current default carries old Tonk chrome styling |
| Email | `email/README.md`, activation HTML/text | Access-service email renderer and browser activation | Activation email redesign is missing |
| Brand | `brand/README.md`, reference playground | Product styles and desktop welcome boundary | Brand website is a separate repository; no website parity claim here |
| Exploration | Root Exploring table | Reviewed for scope only | Excluded from automatic implementation |

## Task conventions

- **Gap**: a decided behavior is absent from the inspected path.
- **Mismatch**: the path implements a different behavior.
- **Reconcile**: main has a deliberate alternative, or the design contract is
  ambiguous. This is a task to settle and document the contract, not permission
  to reverse it.
- **Verify**: source review is insufficient to call it a reproduced UX bug.
- **P1**: core workflow, access clarity or shared styling. **P2**: remaining
  parity/polish. These are planning priorities, not incident severity.
- Sizes: S is a localized change, M spans UI/state/tests, L includes backend or
  a surface migration. No calendar estimate is implied.

## Cosmetic changes

These change styling, layout, static wording or markup using existing data and
operations. Classification follows what changes, not the file extension:
`profile.yaml` and Rust email strings can contain cosmetic HTML, while an HTML
file can also contain substantial JavaScript behavior. This is not a claim that
broad CSS changes are risk-free.

- [x] **H09 — Port the remaining hub wording and action treatment. P2, S, Mismatch.**
  Gooey: HUB and the November 19/26 entries in
  [HISTORY](https://github.com/tonk-labs/gooey/blob/564250d/in-browser/HISTORY.md).
  Main: `space-links.render` still says `No links yet. Make one to bring someone
  in.`, renders middle-dot metadata, and exposes agent links; space actions use
  `copy link`, `duplicating…`, and a filled irreversible removal action. Align
  safe-answer labels, ring treatment for irreversible actions, punctuation and
  removal of redundant notes. This cosmetic slice does not rename capabilities,
  remove agent-link functionality or alter confirmation behavior; semantic role
  and link changes belong to D05 and H06. Keep useful backend error information
  accessible. Test that names retain their case. Depends on D05 for semantic labels.

- [x] **C01 — Port the default theme's visual values. P1, M, Mismatch.**
  Gooey: [default README](https://github.com/tonk-labs/gooey/blob/564250d/default/README.md)
  and `default.css`. Main: [styles.css](../rust/tonk-ui/styles.css) still carries
  aubergine surfaces and condensed headings in the default theme. The cosmetic
  slice is grayscale tokens, straight edges, Gestalte headings, Charter prose,
  system UI text and scoped selectors. Accept native elements, Web Awesome,
  prose and reskins in both themes. Implemented with an explicit per-space
  loading marker and author styles kept after defaults; checks are recorded
  above. S01 retains full packaged nested-view acceptance and legacy CSS cleanup.

- [x] **E01 — Port the activation email presentation. P2, M, Mismatch.**
  Gooey: [email README](https://github.com/tonk-labs/gooey/blob/564250d/email/README.md)
  and `screens/activate.html`/`.txt`. Main:
  [email.rs](../rust/tonk-access-service/src/email.rs) still builds a 360px design
  with remote logo, disc, condensed body and broad action bar. Port the 480px
  task card, system font fallbacks, one link and plain-text equivalent using
  values already available to the renderer. The HTML happens to live in Rust;
  editing its layout is cosmetic work. Preserve sender, activation URL and
  explicit activation/terms semantics. Accept Outlook/Gmail fallbacks, escaped
  content and no tracking. Personalized address/TTL bindings are E02, and any
  browser metadata lookup is A05. Do not send real mail for this template change.

## Localized UI behavior and template integration

These are not purely cosmetic, but the proposed scope reuses existing operations
and does not require a significant system rewrite. Keep them separate from a
CSS-only patch. If implementation reveals new persistence, authority or lifecycle
requirements, move that part into the section below before expanding the task.

- [ ] **H01 — Keep agent setup available after the first connection. P1, M, Gap.**
  Gooey: [HUB, Agent connections](https://github.com/tonk-labs/gooey/blob/564250d/in-browser/HUB.md#agent-connections), BUG-357.
  Main: [profile.yaml](../rust/tonk-core/assets/library/profile.yaml),
  `hub-discover.agents-render`, `data-start-sheet`, `data-contacts-tab`,
  `data-agent-connections`. Setup is in the starter sheet; agents also have a
  separate collection and settings section, not the persistent overview cards.
  Build account and connections cards from real account/connection data; share
  the starter prompt implementation. Accept when setup remains available with
  zero spaces, zero/one/multiple connections, after reload and after removing
  the last connection; copy failure exposes the complete prompt; Escape returns
  focus through question, troubleshooting and setup. Do not copy sample agents.

- [ ] **H02 — Make the whole space row expand; open the space separately. P1, M, Mismatch.**
  Gooey: [HUB, Spaces](https://github.com/tonk-labs/gooey/blob/564250d/in-browser/HUB.md#spaces).
  Main: [profile.yaml](../rust/tonk-core/assets/library/profile.yaml), space row
  around line 1011 and `hub-collection.connected`: `.hub-open` navigates in the
  same tab and `.hub-toggle` is a separate button. Use one disclosure button
  and an `open` link in its panel. Accept Enter/Space, one open panel, repeated
  row clicks toggling it, inert closed content, and a new tab with `noopener`
  that leaves the hub expanded. Include a drawn arrow and a descriptive link name.

- [ ] **H08 — Keep duplication in the hub and finish the action details. P2, M, Mismatch.**
  Gooey: HUB, A space's own actions. Main: duplicate has `open=true`, uses the
  non-inline `space-create.create` path and navigates to the result. Its initial
  name is simply `Copy of {name}`. Accept a numbered unused default name, creation
  of data/views/instructions without people or links, the new row expanded with
  copy focused, and failure retaining the form. Verify read-only duplication and
  write/admin rename against actual authority, not hidden controls alone. Depends
  on H05 and H07 for full default-link and undo parity. The bounded UI slice
  changes naming, navigation, row expansion and focus around the existing copy
  operation; it must not claim those backend-dependent outcomes are complete.

- [ ] **I08 — Reconcile loading timeout and fallback behavior. P2, M, Reconcile.**
  Gooey: loading fails after 15 seconds without a size, or 3 seconds of silence;
  fallback can be an inert timestamped snapshot or a link strip. Main's relay
  deliberately allows long cold startup, uses a 3-second quiet check and explicit
  failures, and implements link-only fallback. Preserve working slow startup.
  Agree on a bounded, truthful loading/retry experience and whether snapshots
  are actually needed (the spec permits a strip instead). Accept cold start,
  explicit failure, late size, retry, unsupported host and screen-reader status.
  Keep this slice to timeout/status/retry wiring around existing loading and
  link fallback. A new snapshot capture/storage system, if chosen, belongs in
  significant noncosmetic work and needs a separate implementation task.

- [x] **E02 — Supply the email template with address and expiry values. P2, S, Gap.**
  Gooey: email README's address-specific preview and expiry note. Main:
  [email.rs](../rust/tonk-access-service/src/email.rs), `send_activation` and
  `activation_email_html`. Pass the recipient address and authoritative token TTL
  through the renderer rather than hardcoding prototype values. This is a
  bounded template/API wiring change, not a redesign of account activation.
  Accept escaped email in HTML and plain text, expiry wording matching the token
  configuration, and unchanged delivery/activation behavior. Depends on E01's
  template structure; does not require A05's optional browser personalization.

## Significant noncosmetic work

These tasks involve data projections, persistence, mutation/undo semantics,
authority, authentication, shared state, host protocols or native application
structure. They should be scoped as functional changes rather than bundled into
a visual port. Reconciliation tasks here may instead conclude that main should
stay as it is; a significant rewrite is not presumed necessary in that case.

| Area | Tasks | Why it is more than a cosmetic port |
| --- | --- | --- |
| Hub data and links | H03–H07 | Live projections, durable credentials, link lifecycle and safe inverses |
| Account and authorization | A01–A03, A05 | Selective custody transfer, recovery contract, authorization steps and optional metadata lookup |
| Agent integration | I01–I07 | Join/session authority, lending, receipts, offline state and chat branches |
| Desktop | M01–M04 | Navigation/window composition, chat migration, cross-window sync and functional controls |
| Style delivery | S01 | Possible guest asset/injection changes; CSS values themselves are C01 |


### Hub data and link lifecycle

- [ ] **H03 — Show real people counts and roles in space rows. P2, M, Gap.**
  Gooey: HUB, Spaces. Main: the same row explicitly omits these until the profile
  records them and shows last-opened time instead. Add a subscribed projection
  of membership count and effective role; do not infer either from ownership or
  fill in prototype values. Accept updates after membership/access changes and
  an accessible row name that includes sync, name, count and role. Depends on H02
  for row markup, and D05 for the role vocabulary.

- [ ] **H04 — Make existing passlinks copyable across visits. P1, L, Gap.**
  Gooey: [HUB, Links](https://github.com/tonk-labs/gooey/blob/564250d/in-browser/HUB.md#links).
  Main: `space-links.made` is `window.__tonkHubLinks`, an in-memory Map;
  `render` offers copy only when that map holds the URL and otherwise instructs
  the person to reset or create a link. Establish authorized durable custody of
  the full link and its private fragment. Accept copying the same link after
  reload and on an authorized second device, without rotating it or invalidating
  another person's link. Retain masking and manual-copy fallback. Requires a
  capability/storage design, not localStorage containing bearer links by default.

- [ ] **H05 — Give the default passlink a durable identity and lifecycle. P1, L, Mismatch.**
  Gooey: root rule 4 and HUB, Links: one default with write access and no expiry.
  Main: `space-links.rows` labels the first active open invite as default,
  regardless of its role/expiry; `make-default` is a best-effort UI follow-up
  after browser creation. Establish an explicit invariant across creation paths.
  Accept that creating another invite, revoking an invite or reloading cannot
  silently turn an unrelated read/expiring invite into the default. Resolve
  local-only/unactivated spaces explicitly; do not silently add remote sharing.
  Depends on H04 and the access contract in D05.

- [ ] **H06 — Reconcile managed view links with copied view addresses. P1, L, Mismatch.**
  Gooey: HUB lists passlinks and views together, each with copy/remove; a view
  grants no access. Main: `space-links.copy-view` copies a concrete route;
  `rows` lists invitations and agent connections rather than saved view links.
  Decide whether a view link is a managed record or just a URL, and how it relates
  to existing publication. Then implement consistent list/create/remove behavior.
  Accept that sharing a view address cannot silently grant write access, and that
  removal promises only the access/URL effect the backend can enforce. Depends on D05.

- [ ] **H07 — Complete hub undo instead of just showing receipts. P1, L, Gap.**
  Gooey: HUB receipts for create, duplicate, rename, name changes and link changes
  include undo where reversible. Main: `hub-discover.receipt` supports an undo
  callback, but `space-create.create`, `space-links.make`, `reset` and `unlink`
  call it without one. Inventory each mutation and implement its safe inverse.
  Accept that undo changes persisted state, survives failure with a truthful
  retry, and cannot erase intervening work. Revoked credentials may not be
  resurrectable: settle reset/removal semantics before promising undo. Depends on
  H04–H06; retain explicit confirmation for irreversible operations.

### Account and authorization behavior

- [ ] **A01 — Offer guest spaces individually when adding an account. P1, L, Gap.**
  Gooey: [PAGES, Adding an account and A guest](https://github.com/tonk-labs/gooey/blob/564250d/in-browser/PAGES.md#adding-an-account).
  Main: [account.rs](../rust/tonk-worker/src/router/account.rs), `finish_link`,
  calls [rotation.rs](../rust/tonk-worker/src/router/rotation.rs),
  `rotate_from_onboarding`, which settles all held principals then retires the
  onboarding account. There is no corresponding `browser-spaces` selection UI in
  the inspected registration path. Build explicit list/add/add-all/not-now and
  selective authority transfer. Accept existing and new accounts, mixed success,
  repeated sign-in, no duplicate transfer, and preservation of all unselected
  spaces. Keep agent-initiated onboarding's deferred offer explicit.

- [ ] **A02 — Reconcile when and how recovery is offered. P2, M, Reconcile.**
  Gooey: PAGES offers recovery only after a failed passkey, with an email ledger,
  24 words, numbered paste/abbreviations and local validation. Main:
  [register.html](../rust/tonk-ui/src/register.html) exposes `use a recovery phrase
  instead` from the outset; [register_dialog.rs](../rust/tonk-ui/src/register_dialog.rs)
  supports an email-free, 12-word recovery path. This is shipped functionality,
  not just stale copy. Keep current phrases valid; settle discoverability,
  identity lookup, word count and accepted paste formats together. Accept accurate
  count/errors, no spellcheck/autocomplete, no accidental submission, and a
  successful real existing-account recovery. Do not convert phrase length by UI edit.

- [ ] **A03 — Reduce agent authorization to the agreed steps. P2, M, Mismatch.**
  Gooey: PAGES specifies at most two steps before the browser sheet, without an
  additional summary step; current connecting steps use verbs and a single arrow.
  Main: [profile.yaml](../rust/tonk-core/assets/library/profile.yaml) has agent,
  spaces, passkey-summary and working panels, plus the removed explanatory
  `The agent can read and write in its own space.` line. Review the live transition
  code before removing any security-relevant information. Accept two readable
  pre-passkey steps, role-limited access, safe cancellation/retry, accurate progress
  and no duplicate grants when a response is delayed.

- [ ] **A05 — Reconcile activation content with available account facts. P2, M, Reconcile.**
  Gooey: task prototype names the account/address and offers `activate Alex`;
  email says the page, not the GET, activates. Main:
  [activate.html](../rust/tonk-ui/src/activate.html) uses generic copy and explicit
  terms acceptance; [activate.rs](../rust/tonk-ui/src/activate.rs) says the link
  carries no address. Keep explicit activation and terms behavior. Decide whether
  a safe metadata lookup should enable personalization, or update the prototype.
  Accept scanner GETs doing nothing, not-mine/expired/retry states, and no display
  of untrusted identity as a verified account fact. Coordinate with E01.

### Agent state and integration

- [ ] **I01 — Join directly from a passlink and provide a leave receipt. P1, L, Mismatch.**
  Gooey: [in-agent, Joining and access](https://github.com/tonk-labs/gooey/blob/564250d/in-agent/README.md#joining-and-access).
  Main: [hosted/join.rs](../rust/tonk-worker/src/router/hosted/join.rs) deliberately
  makes `tonk_join_space` an offer-only call; `tonk_join_accept` performs the join
  after a card choice. Implement the decided direct join with real agent
  attribution, link-limited authority and receipt/leave action. Accept signed-in
  agents, expired/revoked/scoped links, repeated joins and leave; do not discard
  recipient restrictions or existing validation to remove the extra UI.

- [ ] **I02 — Support guest use of a passlink without account sign-in. P1, L, Gap.**
  Gooey: same section, `guest bot` for that chat. Main:
  [hosted/mcp.rs](../rust/tonk-worker/src/router/hosted/mcp.rs) rejects a missing
  bearer token before ordinary calls. Other agent-link mechanisms exist, but
  they do not establish this guest connector experience. Design a credential
  path scoped by the supplied passlink and a defensible guest session identity.
  Accept no account requirement, no leakage between chats, explicit subsequent-
  chat behavior, and usable browser fallback. Host connector installation/search
  is an external dependency, not something Tonk can promise unconditionally.
  Depends on I01 and D04.

- [ ] **I03 — Provide the view-link lending flow with a matching code. P1, L, Gap to verify.**
  Gooey: a view link can lead to a browser request naming the space, agent, app,
  requested role and matching code, authorized with a passkey. Main has broad
  agent approval/device flows and reach checks, but no matching per-view lending
  flow was found in the hosted tool/access paths inspected. First prove whether
  an existing endpoint can serve it; extend that path rather than introduce a
  second grant model. Accept matching request/code in chat and browser, no more
  than the person's role, cancellation returning to the request, expiry and
  replay rejection. Depends on D05; track as an implementation search/spike until
  the end-to-end absence is confirmed.

- [ ] **I04 — Wire view mutations to Tonk's receipt line and agent context. P1, L, Gap.**
  Gooey: in-agent rules require who/what/where, an announced receipt, undo and
  model-context updates after a view action. Main:
  [view/relay.html](../rust/tonk-worker/src/router/hosted/view/relay.html) has a
  `.tonk-receipt` slot, but evaluate/transact responses are sent back to the guest
  without updating that slot or attaching a UI undo action. Trace commands as
  well as direct writes and define a structured receipt/inverse contract. Accept
  a real command changing data, one announced receipt, correct actor and role,
  safe undo, and model context reflecting the final state in supported hosts.

- [ ] **I05 — Add safe undo to agent write receipts. P1, L, Gap.**
  Gooey: root receipts rule and in-agent Rules. Main:
  [propose.rs](../rust/tonk-worker/src/router/hosted/propose.rs), `receipt`, builds
  strips with no undo answer for successful writes; card rendering already
  supports answers. Reuse the mutation history and conflict checks rather than
  a blind head reset. Accept undo of only the intended change, refusal or conflict
  handling after intervening changes, and truthful non-reversible receipts.
  Depends on the inverse contract established in I04/H07.

- [ ] **I06 — Make unsaved view changes recoverable and explicit. P1, L, Gap.**
  Gooey: in-agent Not saved: retain the local edit, hollow disc, `try again` and
  `drop it`, with a tell for agent-originated changes. Main's relay checks sync
  and forwards write results but has no corresponding retry/drop receipt state.
  Verify the local peer's existing durability semantics first. Accept offline
  edits surviving reconnect, no duplicate application, accurate pending versus
  saved words, and drop reverting only that edit. Depends on I04–I05; a UI label
  alone cannot establish durable offline storage.

- [ ] **I07 — Resolve chat branches before implementing save-on-main. P1, L, Reconcile.**
  Gooey's decided in-agent README specifies a branch per chat, pending count,
  save-on-main, conflict choice, undo and host-fork alignment. Main's relay
  explicitly targets `branch/main`; the user-facing chat lifecycle/count is not
  implemented there. Later `branches/`, `permissions/` and `approval/` explore
  alternatives and host chat/fork identifiers are not universally available.
  Confirm the governing model and supported host contract first. Then implement
  branch identity, persistence, merge/conflict behavior and UI together. Accept
  two chats not silently sharing unmerged work, a host fork at the correct
  revision, and no false promise of private changes. Not a CSS port.

### Native desktop structure and behavior

- [ ] **M01 — Port the spaces window to the small hub design. P2, L, Mismatch.**
  Gooey: [desktop, Two kinds of window](https://github.com/tonk-labs/gooey/blob/564250d/desktop/README.md#two-kinds-of-window).
  Main: [ContentView.swift](../desktop/Sources/Tonk/ContentView.swift) uses a
  NavigationSplitView with separate pages; [TonkApp.swift](../desktop/Sources/Tonk/TonkApp.swift)
  starts at 800×600 instead of 420×600. Build the account/space sheets, compact
  window rules and row expansion; preserve working data and navigation. Accept
  360×400 minimum, long names/lists, Mac appearance, keyboard commands and one
  window per view. Existing address-book features need an explicit destination,
  since Gooey leaves that open; do not silently delete them.

- [ ] **M02 — Replace view-window chrome with the line below the view. P2, L, Mismatch.**
  Gooey: desktop A view window. Main: ContentView's `viewSidebar`, `viewDetail`,
  chat model and rounded card arrangement still implement the earlier design.
  Port the 40px bottom line, role, receipts/undo, window drag region and delayed
  traffic-light reveal. Accept edge-to-edge view content, remembered dimensions,
  keyboard navigation and Mac theme. Retiring embedded chat is a deliberate
  product migration: preserve saved chats and decide their access path before
  changing the default. Depends on M01 and I04's receipt contract.

- [ ] **M03 — Integrate the sync disc gesture and keyboard path. P2, M, Gap.**
  Gooey: desktop A space's row and A view window. Main:
  [SyncStatusView.swift](../desktop/Sources/Tonk/SyncStatusView.swift) has a
  functional pause/resume control and status details, not the specified hold
  gesture with receipt/undo. Reuse the real sync command. Accept 500ms hold,
  pointer cancellation, short press opening sync controls, one action per held
  key, reduced motion, and synchronized state in both windows. Depends on M01–M02.

- [ ] **M04 — Port desktop creation, links and connection controls. P2, L, Mismatch.**
  Gooey: desktop A new space, Account settings and shared hub rules. Main:
  [SpaceNameSheet.swift](../desktop/Sources/Tonk/SpaceNameSheet.swift) is a name
  sheet; [RuntimeManageSpaces.swift](../desktop/Sources/Tonk/RuntimeManageSpaces.swift)
  creates by name; [SpaceShareControl.swift](../desktop/Sources/Tonk/SpaceShareControl.swift)
  uses New link/Publish popovers. Add blank/copy/components creation and the
  decided in-place link/connection controls using existing backend operations.
  Accept data-only copies, valid component selection, role limits, passkey for
  increased access and truthful removal/undo. Replace red errors/spinners and
  legacy role/link labels in these flows. Depends on M01, H04–H07 and D05.

### Stylesheet delivery and isolation

- [x] **S01 — Isolate the default space theme from Tonk chrome. P1, L, Mismatch.**
  Gooey: [default README](https://github.com/tonk-labs/gooey/blob/564250d/default/README.md)
  and root rule 1: grayscale spaces, Gestalte headings, Charter prose, system
  UI text; no Tonk aubergine/condensed chrome. Main:
  [styles.css](../rust/tonk-ui/styles.css) defines page-level aubergine tokens and
  `.wa-theme-default` with condensed headings; [portal bridge](../rust/tonk-portal/src/bridge.rs)
  appends the app stylesheet to guest CSS. C01 owns the visual CSS port; this
  task owns any necessary change to stylesheet ownership, asset loading and
  injection through nested guests. First establish whether scoped CSS alone can
  satisfy the boundary; if so, record that result and avoid a pipeline rewrite. Accept native elements,
  Web Awesome, prose, nested views and reskins in both themes, with no accidental
  change to account/chrome styling. Existing authored custom skins must still work.

## Decisions and documentation

These are reconciliation/documentation tasks, not implementation rewrites by
themselves. Their outcomes constrain the cosmetic and functional work above.

- [ ] **A04 — Reconcile light-only task pages with main's deliberate dark mode. P2, S, Reconcile.**
  Gooey: PAGES and DESIGN require light-only task pages. Main deliberately changed
  this in `c0ec36e29` / PR #1363, and
  [style-boundaries.test.mjs](../rust/tonk-ui/tests/style-boundaries.test.mjs)
  asserts that task pages follow the system. Choose and record one rule in both
  repos; do not revert this while importing CSS. Accept matching docs, tokens and
  tests for registration, confirmation, activation and recovery in both schemes.

- [x] **D01 — Replace stale implementation guidance. P1, S, Mismatch.**
  [DESIGN.md](../DESIGN.md) still prescribes square chrome, 13px labels, fused
  FABB bars, overlays, disabled opacity and old colors, contradicting Gooey's
  current sheets/14px labels/scoped tokens. Update the guide and mark obsolete
  plan sections superseded without deleting their history. Accept that a new
  implementer is routed to the right current surface and intentional exceptions
  are explicit. Depends on the reconciliation decisions, not on all UI ports.

- [ ] **D02 — Keep or revise pinning and sorting explicitly. P2, S, Reconcile.**
  Gooey HUB says newest-first; main deliberately landed pinning and alphabetical/
  recently-opened sorting in `27713f663` / PR #1357. Preserve these until the
  product decision changes. Align Gooey with the chosen list behavior and specify
  where a new/duplicated space appears under each sort. Acceptance includes the
  new-item focus behavior without losing saved preferences.

- [ ] **D03 — Repair Gooey's handoff manifest and conflicting current prose. P2, S, Mismatch.**
  `prototypes/CHANGES.md` still says the hub has no change under Next handoff,
  despite the November 26 hub redesign. `in-browser/DESIGN.md` still describes
  the older two-sheet layout and has inconsistent role wording; HUB's field
  error description conflicts with its instruction to retain a plain field
  edge. Update source documentation, regenerate prototypes if needed and cite a
  new handoff revision/tag when approved. Do not use the old tag as proof that
  BUG-357 shipped. Acceptance: source, history, manifest and generated assets
  identify the same behavior. Requires work in Gooey; no edit made by this audit.

- [ ] **D04 — Resolve the branch and approval model across Gooey. P1, M, Reconcile.**
  In-agent's chat-branch model is presented as decided, while newer branch and
  approval folders are explicitly exploratory. Record which requirements govern
  shipping and which remain experiments. Specify host capabilities required for
  chat identity/fork notifications. Acceptance is a concise authoritative decision
  with examples of two chats, two agents and two people; prerequisite to I07 and
  the chat-only guest lifetime in I02. [Tonk’s design guide](../DESIGN.md#edits-and-access-across-chats) now records the shipping behavior for all three examples and the host identity requirement. Reconciliation in Gooey remains open.

- [ ] **D05 — Reconcile roles, links and access reduction with real authority. P1, M, Reconcile.**
  Gooey names read/write/admin, has no agent links, and expects reductions in
  delegated access without a fresh passkey. Main's
  [hosted access model](../rust/tonk-worker/src/router/hosted/access.rs) distinguishes
  read/write/share; profile agents render `full access & sharing` and some
  passlink-derived revocations require custody/passkey. Define mappings and
  supported reduction mechanisms before changing labels. Acceptance: each shown
  role reflects enforced capabilities; delegated versus passlink access stays
  distinguishable where needed; removal never promises immediate revocation that
  the backend cannot deliver. Coordinate with H05–H06, I01–I03 and M04.

## Runtime verification tasks

- [ ] **V01 — Run the browser parity matrix. P1, M, Verify.**
  Cover hub/starter/account/agent/device/join/activation/walls, loading, empty,
  offline, cancellation, retry and duplicate action. Compare 320/375/1280px and a
  short viewport, pointer/touch, light/dark as agreed, keyboard and reduced motion.
  Specifically test held Enter/Escape and double-clicks crossing newly revealed
  steps; source handlers do not establish comprehensive coverage. Capture actual
  failures as bugs, not every textual difference as a runtime failure.

- [ ] **V02 — Run the hosted agent matrix. P1, L, Verify.**
  Check signed-in/guest, read/write/admin, inline/fullscreen/docked where supported,
  theme propagation, nested-frame restriction, text fallback, load/retry, receipt,
  context update and undo in actual supported hosts. Current source has rendering,
  local fonts, display-mode requests and fallback; those are not missing merely
  because other interaction pieces are incomplete. Keep host-specific unsupported
  capabilities explicit. No external-host verification was performed for this audit.

- [ ] **V03 — Verify desktop interaction and accessibility. P2, L, Verify.**
  After M01–M04, run both window types with long names, minimum sizes, retained
  focus, shortcuts, reduced motion, VoiceOver, sync changes in another window,
  failures and close/reopen. Preserve working account and data behavior during
  the visual migration. Static Swift inspection is not a visual acceptance test.

- [ ] **V04 — Verify mail rendering and the external brand boundary. P2, M, Verify.**
  Render HTML/text email variants without sending; check common mail-client
  fallbacks separately. Inspect the actual website repository/deployment before
  claiming brand parity: Gooey's playground is a reference, not a complete site
  specification, and the website is not implemented by this Tonk main checkout.

## Already present or intentionally retained

Do not reopen these as wholly missing features:

- Hub sheets, inline creation, rename/duplicate/delete/leave operations, real
  link role/expiry options, copy fallback, receipts infrastructure and form retry.
  Tasks above describe the remaining behavior gaps, not a wholesale rewrite.
- 700ms email lookup, known/new account handling, passkey registration and
  existing recovery. The discrepancy is A02 and A01, not absent onboarding.
- Device and agent task-sheet markup, working progress/error states and explicit
  activation with a not-mine path. Final visual/step parity remains V01/A03/A05.
- Hosted ask/tell/strip cards, guarded proposals/conflict checks, local Plex fonts,
  theme and fullscreen plumbing, cached loading height and link-only fallback.
- Desktop sync pause/resume and real space operations. Their integration and
  presentation need porting; their backends need not be invented again.
- Backend identifiers/CLI terms are not renamed solely because visible labels
  now say passlink/view. Public API migrations require their own compatibility work.

## Explorations excluded from the implementation backlog

Gooey's root marks these as exploring: `branches/`, `permissions/`, `approval/`,
`in-chat/`, `version-control/`, agent-account provisioning and `blank-space/`.
The latter contains Little writer, Data soup and Agent tickets with cards “for
now”; its theme boundary remains open. Paper exports are design references.
Their existence is not evidence that main is broken. Use D04 to settle overlap
with the older in-agent specification. Do not ship these wholesale as bug fixes.

Desktop Data remains based on Figma frames and its theme is explicitly open.
The main tree inspector is not declared incorrect solely for differing from that
unfinished presentation; its detailed visual acceptance needs a settled source.

## Implementation order

1. **Cosmetic pass:** H09 and E01; prepare C01 separately from its S01 loading
   dependency. Preserve capability meanings and account behavior. A04's theme
   decision precedes changing task-page light/dark behavior.
2. **Bounded UI pass:** H01 and H02 for BUG-357 and space-row behavior, then H08,
   I08 and E02 as separately reviewable changes. These involve handlers or template
   wiring; they are not part of a strictly CSS/HTML-only patch.
3. **Resolve contracts:** D01–D05 and the reconciliation items A02, A04–A05,
   I07–I08. Record intentional differences before changing them.
4. **Functional work:** scope the significant noncosmetic section independently.
   H04/H05 precede durable/default-link promises; H07 and I04–I06 need safe inverse
   operations; A01 changes custody; I07 waits for D04. M01–M04 and S01 require
   their own migration/compatibility checks.
5. **Verification:** apply V01–V04 to each affected slice. Cosmetic completion
   does not imply completion of a related functional task.

No product edits, deployment, commits, push or issue creation are implied by
checking off the audit. Each implementation task needs its acceptance evidence.

## Checks run

- Gooey `node prototypes/build.cjs --check`: passed; 18 generated files current.
  This establishes freshness, not correct runtime behavior or an accurate changelog.
- Tonk targeted Node suites: **52 passed, 0 failed** across `hub-form-recovery`,
  `library-elements`, `style-boundaries`, `in-agent-fonts`, `activate-copy`,
  `approval-progress`, `page-mount` and `boot-wall`.
- These tests protect current behavior, including deliberate divergences. Passing
  is not proof of Gooey parity. No full Rust build, browser flow, native desktop
  session, real email send or external agent-host session was run for this audit.


### December 1 implementation checkpoints on the directory PR

- **Hub overview.** The hub lists the active account, OAuth agents and ordinary agent connections. The packaged browser test counted an ordinary connection after connecting and reloading, then removed the last connection and checked the overview again.
- **Per-space people and roles (H03).** Read-only joins skip the shared roster write, so counting roster rows undercounts people. The hub row checks the selected device’s local space proofs and displays read, write or share. The access service records the signed-in beneficiary of a new agent-created space handoff and each completed email invitation. Ordinary passlink joins, guest-space adoption, departures, grant expiry and revocation still need lifecycle accounting before the hub can display an exact total.
  The people count is the number of distinct signed-in account DIDs with current membership in this space. Include read-only accounts and the signed-in founder. Exclude signed-out guest profiles and agent identities. A second device or a repeated join by the same account adds zero. Signing out of a device does not end membership. Leaving the space or losing the last valid grant removes the account from the count. An unaccepted link adds zero; accepting a guest space into an account counts that account once.
  A missing or incomplete membership history is an unknown count. In particular, an existing space with one roster row can also have a signed-in reader whose join produced no shared row.
- **Guest spaces at sign-in (A01).** The hub offers individual spaces, add all and not now. Packaged Chrome tests selected a guest space on first sign-in and on returning through another deployment, then pushed it to the account's deployment. A separate browser test added one of two guest spaces, deferred the other and reloaded. Worker tests cover preservation of read-only authority and retirement of the source after its last space moves.
- **View-link lending (I03).** The hosted MCP tool `tonk_request_view_access` creates a ten-minute, origin-bound request for one agent and one space. The approval page names both, shows the matching code, and offers read or write within the person's delegatable authority. The existing passkey grant flow publishes the chosen role to the agent's space. The browser and MCP test exercises dismissal, retry, a read receipt, a successful query, a refused write and single-use redemption. These checks passed on the packaged UI with a local hosted MCP worker, an MCP SDK client and a Chromium virtual passkey. A second run chose write and successfully edited the space without sharing authority. The live ChatGPT interface remains untested.
