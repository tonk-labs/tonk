# Space lifecycle and collaboration

> **Out of date:** the `tonk account` commands (`login`, `logout`, `status`,
> `sync`, `devices`, `space`) and `tonk link` were removed from the CLI
> (#982, #1025). Journeys below that use them describe the old flow. For the
> current CLI, run `tonk help -g`.

## Summary

A space starts as a local repository registration, an account-owned hosted
repository, or a joined shared repository. A person can select, create, adopt,
bind, write, link, synchronize, invite, join, revoke, unbind, unregister, or
delete it. Each action changes a different combination of local site data,
registry state, directory binding, account ownership, remote hosting, upstream
tracking, and shared authority.

The central rule is local-first: local-only and retained local replicas remain
usable without account service. Linking adds account ownership and hosting; it
does not replace the repository or silently move a space between accounts.
Unbinding changes selection only. Local removal and hosted deletion are
different destructive actions.

## The simple case

Signed out, the person runs `tonk space new garden`. Tonk creates a canonical
site, registers it under `garden`, binds the current directory, and places its
custody in a lazily created local onboarding account. The person defines
concepts, writes data, and renders views entirely locally.

After `tonk account login`, Tonk rotates the same repository and data into the
passkey account's authority and custody. Hosting remains explicit:
`tonk space link garden` lists it in the account directory, configures its
upstream, and synchronizes it. On another device, `tonk account space pull
garden` creates the local replica and registration.

The owner runs `tonk invite`, sends the URL, and a recipient runs `tonk join
'URL#fragment' --name shared-garden`. The recipient receives a joined space and
can synchronize within the delegated authority. If the owner revokes the
invite, later remote operations are rejected while any already-local replica is
handled according to the documented local authority boundary.

This import is separate from `tonk space link NAME`: join creates a local
replica from invitation authority, while space link attaches an existing local
space to an account and hosted service.

### Desktop contact lookup (preparation for `COLLAB-02`)

In the redesigned Desktop Address Book, **Add Contact** accepts a name and
an email or account key. **Look Up** sends the email to the selected Tonk
server. A confirmed account shows its DID for review; **Save** records that DID,
email, server, lookup time, and local labels in the existing address book on
this Mac. Searching contacts also matches the saved email. Entering a DID
manually remains available without a network request.

Unconfirmed registration, no account found, and suspended accounts have distinct
messages and cannot be saved from the email. A network failure, rate limit,
redirect, or inconsistent account document offers no key and permits retry.
Changing the input invalidates the old result; closing the sheet or changing
accounts discards an outstanding lookup. Editing an existing contact keeps its
key fixed while allowing name/label changes. Old contacts without email metadata
continue to load.

This is a directory assertion from the lookup date, not a continuing guarantee
of email ownership. Saving a contact does not grant space access. For a missing
account, choose a space and explicitly **Send Invite**. Pending, suspended and
unavailable lookup results do not offer sending. Existing labels, including
“Verified”, remain personal annotations.

Focused native tests cover HTTP results, response binding, stale reads, legacy
persistence and account separation. Production lookup and a full signed-in
Desktop invitation journey are not claimed by those tests. Implementation and
execution evidence: [contact lookup plan](../../../plans/2026-10-21-desktop-contact-email-lookup.md).

### Email invitation and account creation (`COLLAB-02`)

**Send Invite** binds the selected account, email and space to a durable delivery
ID before dispatch. The service checks the sender's account and space authority,
stores the original signed grant, and sends a seven-day `/email-invite#…` locator.
A timeout is shown as unconfirmed delivery; retrying after reopening the desktop
reuses the same ID and original grant. The mail transport uses a stable
idempotency key with bounded attempts and cooldown. Sending creates no contact
with a placeholder key.

The emailed page offers **create account or sign in**, using the existing passkey
and email-confirmation ceremony. Signup returns to the exact local invitation
route, including after profile reload. **Join Space** requires the account whose
confirmed email matches the invitation; a forwarded locator and an unconfirmed
account cannot gain access. A successful claim pins its recipient; repeating it
returns the same completion and imports through the normal join path. Service
completion preserves the original inviter and space owner.

The native HTTP/worker regression exercises sending, captured delivery, duplicate
send, actual enrollment and email confirmation, wrong-account refusal, repeat
join, and Alice/Bob/Carol provenance. Four service tests cover restart, races,
revoked devices, expiry, cancellation, quotas and a lost transport acknowledgement.
Desktop tests cover durable retry IDs and account separation. Browser execution,
production email delivery and cross-device recovery have separate evidence in the
[email invitation plan](../../../plans/2026-10-21-email-invite-onboarding.md).

### Invite an existing contact (`COLLAB-02`)

In the Desktop Address Book, a contact's detail and its context menu offer
**Invite to a space…** for anyone other than the signed-in account. The sheet
lists my spaces the contact has not already joined. **Copy invite link** mints a
link only that contact's account can claim. The grant names the chosen space and
the contact's account key, which is the root DID that an email lookup saves and
that a roster lists. The link is kept on this Mac, copied, and recorded in
Activity. It then appears in the space's Links as “Link for <name>” with Copy
and Revoke. There is no Reset, because no other account can use the link. The
app refuses a worker response that is open, or that is addressed to anyone
else. Sending this link by email is not offered yet: the email invitation above
is only for addresses with no account.

Opening the link signed in as the contact claims it through the ordinary
`/join` path. Any other account is refused with “This invite was issued to a
different identity.” A contact saved from a manually entered device key, rather
than an account key, gets a link nobody can claim. Desktop model tests cover
minting, retention, journal, telemetry and wrong-audience rejection. Worker
tests cover the targeted claim and the refusal. A signed-in claim of a link
minted from Desktop has not been run end to end.

### Personal links in Hub (`COLLAB-08`)

In **Spaces**, expand a space and open **Sharing**. **Copy link** gives the
inviter the same personal link after a reload. A recipient who chooses
**Request access** waits until an authorized inviter device has Sharing open
to sign their grant. **Replace link** settles eligible pending requests and
closes the old link to newcomers. Members keep their independent grants and
can reopen the space after a reload.

The [Hub browser tests](../../../tests/e2e/hosted-agent/hub.test.mjs) cover
replacement and the separate **Members** email invitation flow (`COLLAB-02`).

### Invitation sender (`COLLAB-01`, `COLLAB-02`)

When Alice invites Bob and Bob mints a new invitation for Carol, Carol's
invitation and membership provenance name Bob as inviter. Alice remains the
space's founder. This applies to new worker and CLI invitations, including
CLI onboarding and linked accounts. Forwarding an existing URL keeps its
original signed sender. Older links retain their previous attribution and do
not establish a verified sender.

> Technical note: the leaf grant signs the minting account DID. Its authority
> path must connect that account to the signer through identity grants; a
> space-sharing grant cannot authorize impersonating the upstream owner.

Native regressions exercise confirmed email lookup, competing address-claim
refusal, targeted invitations and wrong-recipient rejection, then inspect the
persisted Alice → Bob → Carol provenance and founder role. The CLI also pulls
Carol's invitation back into Alice's replica. See the
[worker spike](../../../plans/2026-10-20-identity-discovery-spike.md) and
[CLI verification](../../../plans/2026-10-20-cli-invitation-sender-attribution.md).
These checks do not verify browser rendering, real email delivery, interrupted
claims or cross-device recovery. Desktop contact lookup and email onboarding
are covered separately above.

### Duplicate a space (`SPACE-14`)

From the Hub row's **more** menu, **duplicate** opens a named creation dialog
with “Copy of …” prefilled. Cancel closes the dialog before creation. Submit
shows **duplicating…**, prevents repeat submission while pending, and opens the
new space once its copy completes.

The new space carries the source's current main-branch data, definitions, and
indexed blobs. It has a fresh DID and creator ownership. Source membership,
invitations, grants, repository metadata, remotes, other branches, history, and
seed-installation records do not carry over. Content entity references remain
intact; edits to the copy do not edit the original. Normal new-space account
hosting policy applies independently of the source's provider.

The source must be available on this device. An unreadable source fails before
allocation. A storage failure after allocation can leave an unfinished copy;
the dialog reports failure and asks the person to check their spaces before
retrying. Restart, lost-response, remote-hydration, and concurrent-change
recovery remain unverified. Existing Hub screenshots predate this menu action.

### Share-menu presentation decision

The browser calls the transferable artifact a **share link**. The v0.17 FABB
has one **copy share link** row. Selecting it opens an attached panel and starts
the real invite mint once. Pending, copied, and retryable failure feedback stays
in that panel; a double-click cannot rotate the credential twice. Accountless
sharing keeps the initiating space visible, raises **add an account** through a
typed contained task, then restores the share panel. Clipboard work still needs
a fresh gesture after an account or sync repair.

Members has its own attached, scrollable panel. It renders the live count,
names, owner/admin labels, and **you** marking the current profile. Reset,
update, and retract frames repaint the panel without a body-mounted dialog.
The current membership projection has no authoritative relationship kind,
parent ID, or last-active timestamp, so the reference's people-agent map remains
blocked on a data-contract decision. The product does not infer agent edges or
activity from roles or row arrival time.

Account linking migrates the founder membership together with its name and
role. Account-name sweeps also repair older retired-founder rows when retained
delegations establish the identity association; see [B-07](../bug-triage.md#b-07-renamed-account-retains-an-old-founder-membership-in-a-space).

This source-derived update covers `COLLAB-01`, `COLLAB-05`, `WEB-04`, and
`WEB-05`. Browser component regressions exercise copy completion and popup
geometry; existing screenshots retain their older visual provenance.

### Share control space-binding decision

The FABB's share control answers for the space the bar names, and it learns
that space from the bar rather than from the page around it. A bar that is
rendered before its route has resolved the space is stamped again once the
space lands, and the share control is included in that second stamp along with
the space name, the sync disc, the switcher and the member roster.

This matters because a share control bound to no space is silent rather than
broken: it opens no invite subscription and dispatches no mint, so **copy link**
renders, hovers and takes the click while producing no **copying...**, no
**copied** and no **couldn't copy**. The documented Share behaviour above is
unchanged; what changed is that the control now reliably has the space it needs
in order to honour it. The Hub's own copy-link already re-delivered the space to
the same control, which is why the Hub copied links while the FABB did not.

This source-and-browser-tested binding decision restores `COLLAB-01`,
`COLLAB-05`, `WEB-04`, and `WEB-05` on 2026-09-17. No screenshot was recaptured
because every rendered state of the stack is unchanged.

### FABB naming and explicit agent invitation decision

The in-place FABB rename remains an edit while ordinary whitespace is typed;
Enter or leaving the field commits the complete trimmed name. A blank space's
content no longer mints an agent invitation automatically. **Connect agent** is
available from every space and mints only on explicit panel intent. Its copied
value contains the complete task, `tonk join` command, privacy warning, expiry
and revocation guidance, and the literal `Agent connection confirmed` success
boundary. The panel queries raw response attributes so previously seeded spaces
do not depend on a new standard-library concept.
The rename starts in a single-line text control with its caret after the current
name, so Safari accepts the first typed character inside the FABB shadow root.

This source-and-browser-tested interaction decision refines `SPACE-03`,
`SPACE-04`, `ACCT-C14`, and `DATA-02`. Component coverage proves explicit mint,
retry, old-space query compatibility, and complete prompt rendering. The local
CLI import and fresh account browser journey remain separate integration gates.

### In-space task ownership decision

Share, agent, activation, sync-repair, and account decisions use one contained
FABB presenter. A native modal in the trusted page provides whole-space
modality, while the guest supplies only a versioned purpose, request identity,
translated edge rectangle, and dismissal policy. It cannot supply privileged
HTML. A second task is rejected as busy; stale results cannot settle a later
request; resize, drag, and visual-viewport movement reseat the same form.

Cancellation and completion restore the exact initiating panel and focus in
the same space. Account setup is a distinct anchored presentation of the real
registration ceremony: it keeps passkey, email activation, resend, retry, and
recovery behavior, and does not route through Settings. Guest disconnect
releases the trusted modal and its portal lease.

### Space-switcher and absent-space presentation decision

The FABB space switcher reads the convergent account space directory, not the
device-specific replica index. It lists each non-active directory entry once,
uses the directory's mirrored name so an unreplicated space is still legible,
and keeps the existing seven-row limit with `more` as the path to the complete
Hub directory.

Opening a space that is neither local nor accessible leaves the FABB available
as the route to those other spaces and replaces the old generic centered alert
with the same stone/ink edge wall used by the join ceremony. The state carries
the Tonk wordmark, a plainly worded explanation, and a 40px desktop/44px compact
join action; light/dark palette, keyboard focus, reduced motion, and tactile
press behavior follow the surrounding Rust UI contract.

This is a source-derived presentation decision for `SPACE-11`, `UI-04`,
`WEB-04`, and `WEB-05`. The focused query, DOM-frame, and profile-library tests
cover the authored contract; running-product browser evidence remains distinct.

### Ticket links and public spaces decision

An audience-open invite is a ticket link: the space's own address with the
seed of a fresh key as its fragment, `/space/{did}#{seed}`. The inviter leaves
the delegation chain in the space as that key's ticket, so the link carries no
authority of its own. Opening it derives the key, claims the ticket from the
space's access service, and joins as an `access=` link does. Taking the ticket
back hides the grant from the next claim; revoking the delegation is what stops
a recipient who already claimed.

Publishing a space leaves a read-only ticket for a public principal every
client can derive (seed `blake3("")`), and every account holds a powerline from
it. Anyone who opens the space's bare address, `/space/{did}`, with no access of
their own claims that ticket and reads the space as an observer: not a member,
on no roster, holding no key. Their FABB sync disc is half filled, the same
disc as a paused space (neither syncs its own changes), reads "sync: read-only,
observing", and offers no share or agent link. Unpublishing takes the ticket
back and revokes the delegation, so earlier observers stop reading too, and the
next visitor meets the private wall.

Publishing is offered in the FABB to whoever runs the space (founder or admin)
and in the command palette as "make space public" / "make space private".

> Technical note: the claim is a `/use/get/ticket/claim` invocation whose
> subject is the ticket's holder (the key) and whose `space` argument names the
> space that keeps it. The holder invokes it itself, needing no proof, or a
> principal it delegated the claim to presents the chain. The access service
> verifies it like any invocation and answers with the bytes at
> `{space}/ticket/{subject}`, so a claim reaches only its subject's ticket. The
> bare address may arrive percent-encoded: Cloudflare's asset handling
> redirects `/space/did:key:…` to `/space/did%3Akey%3A…`, and both name the
> same space.
>
> Opening a space's own address mounts its view before the space is on the
> device, and the view's subscriptions wait for it. When the join installs
> the space it hands them the space, so the page renders it where it is, with
> no reload. A ticket link's address carries its seed, so after the join it
> gives way to the space's own address in place of the history entry, again
> without a load, and Back does not lead to the seed. A join that finds the
> space already present, as a page that opened its own new space does,
> changes nothing.

A link opens on the host that minted it. A recipient who keeps their account
on another host (a link from tonk.network, an account on tonk.foundation)
joins it there in one of two ways:

- Paste it into that host's bare `/join` page, which no longer returns home:
  it shows a field for a share link from any host.
- Carry it in the address, as `/seed/<url>` carries a definitions URL:
  `https://tonk.foundation/join/https://tonk.network/space/{did}#{seed}`. The
  link's seed stays the address's fragment, so no server sees it.

Both run the ordinary join on the carried link, so the ticket is claimed from
the host that minted it and the space's remote is that host. A pasted link
never enters the address bar or the history. A carried address that does not
redeem shows the failure wall; on the paste page the field stays beneath it
for another link.

This is the presentation decision for `COLLAB-01`, `COLLAB-03`, `COLLAB-06`,
`COLLAB-07`, `WEB-16`, `WEB-17`, and `WEB-18`.

### FABB stack pointer-tolerance decision

The 7px between two rows of a stack is presentation, not dead ground. Each row
answers the half-gap above and below it, so a pointer travelling down a stack
is always on a row and a press aimed just off a row still lands on it. A
stack's outer edges keep their reach to themselves: the page above it and the
bar below it stay free.

A sub-stack opened by hover — the space switcher hanging off `open` — stands
for a further 320ms once the pointer leaves the row that opened it, and coming
back inside that beat cancels the retreat. Entering a different row ends its
neighbour's grace at once, so only one sub-stack is ever up. Nothing else
changes: a row picked open stays open until the stack closes, keyboard focus
still opens and closes a sub-stack directly, and a coarse pointer still gets
in-place disclosure rather than sideways flight.

This source-and-browser-tested interaction decision refines `SPACE-11` and
`UI-04` on 2026-09-16. No screenshot was recaptured because the stack's gaps,
geometry, and resting appearance are unchanged to the pixel.

## The interaction, event by event

```mermaid
stateDiagram-v2
    [*] --> resolving
    resolving --> local_only : new while signed out
    resolving --> owned_pending : new while signed in or link local space
    resolving --> joined : claim invite
    local_only --> owned_pending : account link
    owned_pending --> owned_hosted : provider and directory settle
    owned_hosted --> replica : account-space pull on another device
    joined --> revoked_local : invite/device authority revoked
    local_only --> data_only : unregister with keep-data
    data_only --> local_only : adopt site
    local_only --> deleted : local remove
    owned_hosted --> remotely_deleted : hosted-space delete
    resolving --> settled : list, status, no-op, reject, or unbind
```

### Resolve

Every space-scoped CLI invocation resolves selection using `--space`, then
`TONK_SPACE`, then the nearest ancestor binding. Commands that name a space
explicitly resolve that registered name. Account directory pull accepts a
unique name or exact repository subject; ambiguous names require the subject.

`space new` validates the slug, detects registry/site collisions, chooses a
canonical or explicit `--site` path, and distinguishes creating a new site from
adopting an existing one. Signed-out state selects local-only creation under a
local onboarding account. A valid active account selects passkey-account
ownership, but customer/provider readiness still controls whether hosting
settles immediately.

`space link` resolves one registered space and the active account for that
space's exact profile. The profile must report the same registered account root
as the local account record. A space already owned by that root is a resumable
link; joined, foreign-owned, missing, signed-out, or mismatched-account targets
are rejected before ownership mutation. Before the first ownership transition,
recorded invitations for the exact repository and durable non-owner members
also block linking. Once same-account ownership and authority agree, later
shares do not prevent an interrupted link from resuming, but an upstream for a
different content service still does.

Invite creation resolves the selected repository, its upstream and named
remotes, invite kind, link origin, remote embedding, and shortening policy.
Join resolves the URL fragment, authority audience, remote, requested local
name, and collisions before registration.

### Exit early

List, status, help, dry-run, and notation-preview paths do not mutate the space.
`space rm` confirmation decline, Hub removal cancellation, `space unbind` with
no exact binding, identical data writes, already-configured idempotent
migrations, and rejected ownership changes finish without unrelated writes. In
the Hub, Escape closes the confirmation and restores focus to the remove action
for the same row.

Invalid names, missing selection, stale bindings, ambiguous account-space
names, invalid invite URLs/DIDs, wrong recipients, absent upstreams, and
diverged branches report actionable errors. No command should create an empty
site merely to discover that its precondition failed.

### Cross a boundary

Local creation crosses its boundary when site data, registration, or binding is
first written. Those writes need an order and recovery rule so a crash produces
an adoptable site or removable stale entry, not an invisible orphan.

Signed-in creation and `space link` cross several boundaries: retain account
authority/ownership, record the account directory entry, request hosting,
configure remote/upstream, and synchronize. Remote acceptance can precede a
lost response. Retry must recognize the same repository subject and never
create a second logical space or transfer foreign ownership.

> **Technical note:** If the profile that created a local repository is no
> longer available, link recovery may derive the account-root delegation only
> from that repository's retained Ed25519 signer. Tonk validates and persists
> the recovered prefix before using it for provisioning; a repository without
> its signer remains un-linkable through this recovery path.

Invite minting crosses an authority boundary when the delegation is minted and
may cross remote boundaries when it pushes the repository or shortens the URL.
Joining crosses a boundary when the recipient redelegates/retains the claim and
registers the repository locally. Revocation crosses when the immutable
revocation is published, not when a local UI row disappears.

Local `space rm` crosses a filesystem boundary; `--keep-data` deliberately
crosses only registry/binding boundaries. The Hub crosses the same local
removal boundary only when the confirmation action for that row is submitted.
Hosted-space deletion crosses an account-service boundary for an exact
repository subject and is described with account deletion review.

### Remain in flight

Writes with an upstream normally auto-pull before the transaction and auto-push
after it. `--no-sync` or `TONK_NO_SYNC` omits those remote stages. `--dry-run`
omits both commit and sync. A local commit can therefore succeed while its
post-push fails; output must say local work is ahead and retryable.

Provider activation, hosting, account-directory publication, and first sync can
settle at different times. Customer Registered or Suspended state must not
erase the local space. A queued hosted transition resumes after activation.

Concurrent local commands can change the same registry, binding, branch, or
site. Remote peers can move upstream while push/pull is running. Operations use
locks and compare the target repository/head rather than display name alone.

### Settle

Local creation settles with one site, one registration, and the intended
binding. Account-owned creation or link settles only when ownership is durable
and any deferred hosting/sync state is explicit. A same-account retry continues
the idempotent provisioning, custody, sync, and account-directory work even if
an invite was minted after ownership committed. Another device must be able to
discover the exact repository subject through the account directory.

Join settles with authority addressed to the local onboarding account and a
local registration that names the original repository. A later account login
unites that onboarding authority with the passkey account without changing the
subject. Created-space custody rotates to the passkey account; invite-seed
rotation remains browser-only and must be reported explicitly.

Status settles with one of no-upstream, synced, ahead, behind, or diverged plus
the current local hash. An unreachable or revoked remote is an error/variant,
not permission to rewrite refs.

Unbind settles with data and registration unchanged. `rm --keep-data` settles
with an adoptable, unregistered site. Destructive local removal settles only
after data and registry/binding state agree, or reports an explicit partial
state that recovery can inspect. A successful Hub confirmation removes the
exact subject from the profile listing and then removes its row from the Hub.

## Modifiers

| Modifier | Set at the start | Changed while in flight |
| --- | --- | --- |
| Surface and input | CLI performs lifecycle/data operations; browser routes expose account/space state and interaction. TTY affects confirmations and progress. | A browser view cannot redirect a running CLI's fixed repository subject. A pipe closing changes output only. |
| Local account state | Signed out creates local-only under an onboarding account; active account can own/link; provider-free/unhydrated states restrict remote stages. | Login reconciles pre-account work after the command; concurrent login/logout cannot retarget an in-flight subject. |
| Customer state | Active hosts; Registered queues; Suspended/unreachable keeps local work but blocks service. | Activation may resume queued work; suspension causes remote failure without deleting local state. |
| Space relationship | Local-only, owned, joined, data-only, and deleted targets admit different verbs. | A relationship change invalidates the operation rather than widening authority. |
| Connectivity and actor | Offline supports documented local operations; sync/invite shortening/hosting need services. | Concurrent head, ownership, registry, or revocation changes are detected and reconciled. |
| Output mode | Human, JSON, notation, quiet, file, stdout, and dry-run have explicit commit/output contracts. | Broken output does not decide commit; a command must not replay a mutation merely because stdout failed. |

## Cancel and interrupt

| Event | Before crossing a boundary | After crossing a boundary |
| --- | --- | --- |
| Explicit abort: Cancel, Back, declined confirmation, or Ctrl-C. | Confirmation decline/Ctrl-C leaves site, registry, binding, branch, and remote unchanged. | Stop at an atomic boundary, report partial local/remote state, and make retry inspect the repository subject and head. |
| Competing user action: navigate, switch profile or space, or run another command. | A second operation is serialized, rejected, or targets its independently resolved state. | The original account, space subject, site, and branch stay fixed; concurrent mutation produces conflict/retry, not target drift. |
| Alternate completion: callback, blur/Enter submit, or another actor completes the target. | Re-read idempotent state before creating/linking/joining. | Duplicate link/join/push/delete recognizes the same subject/generation and cannot create a second registration or owner. |
| Service failure: offline, timeout, non-2xx, malformed response, expired session, or passkey rejection. | Local-only work proceeds where promised; remote-required work fails before remote-dependent mutation. | Preserve committed local work and remote uncertainty separately; status/reconcile precedes retry. |
| Surface termination: reload, tab close, browser crash, terminal close, SIGTERM, or process crash. | No state should be created for rejected/preflight paths. | Restart finds site/registry/account/remote checkpoints and completes, adopts, rolls back, or explains them. |
| Concurrent target change: another tab/process/device edits, deletes, revokes, suspends, or replaces the target. | Validate subject, ownership, account generation, and branch head. | Abort stale writes, show divergence/revocation/deletion, and preserve unrelated/local replicas. |
| Input or context change: autofill, authenticator change, TTY-to-pipe, stdin close, directory or environment change. | Resolve selection and input mode once. Broken/empty stdin is rejected before mutation. | CWD/env changes cannot retarget; input/output errors after commit report the committed state. |
| Local durability failure: state locked, read-only, full, missing, malformed, or partly written. | Fail before remote work when possible. | Leave an explicit adoptable/recoverable checkpoint; never report a hosted/linked/deleted result that local state cannot represent. |

## Interactions with other systems

**Identity and account authority.** Repository subject is stable identity;
registration names are local labels. Ownership and invite authority are UCAN
relationships. Link is the only local-only-to-account ownership transition and
cannot transfer a foreign space.

**Local durability.** Site data, registry, bindings, branch refs, and account
directory facts have separate stores. Crash tests must inspect them all.

**Remote service and sync.** Remote registration, upstream selection, hosting,
account directory, and branch synchronization are related but distinct.
Automatic sync wraps committing writes and leaves explicit ahead/diverged state
on failure.

**Concurrency and multi-device.** Another process can mutate local registry or
branch; another device can mutate account facts/upstream or revoke authority.
Tests need two independent stores, not merely two handles to one actor.

**Output, errors, and recovery.** Every write reports whether the local commit
occurred, whether remote sync occurred, and what command safely retries. JSON
must preserve those distinctions.

**Accessibility, TTY, and machine output.** Destructive prompts only appear on
TTY and have a non-interactive explicit flag. stdout is data; warnings and
progress are stderr. Browser space failures need visible, keyboard-accessible
recovery rather than an empty home.

**Privacy and telemetry.** Invite fragments and delegation material are
sensitive. Telemetry may record static command names, never space names, paths,
URLs, DIDs, data, or argument values.

## Edge cases

- No selected space and a stale binding whose registered space was removed.
- Parent and nested bindings disagree; explicit flag/environment overrides both.
- Custom `--site` points to an existing site, a non-site directory, a symlink,
  read-only location, or a site already registered under another name.
- Signed-in new space while customer activation is pending: ownership can be
  durable before hosting is available.
- `space link` retries after ownership committed but provider response was lost.
- The creating profile is gone, but the local repository retains its signer.
- An invite is minted after ownership commits but before account publication
  settles; retry must preserve the invite and finish publication.
- Same local label maps to a different repository subject in an account.
- Account directory has duplicate display names; pull by name is ambiguous.
- Pull fetches data but crashes before registry/binding creation.
- Auto-pull succeeds, local write commits, auto-push fails.
- Upstream moves between status and push or between fetch and ref update.
- Invite has zero, one, or several candidate remotes; `--no-remote` and
  `--no-shorten` change independent parts of the URL workflow.
- Invite is claimed twice, by the wrong root, after revocation, or while the
  origin/shortcut service is unavailable.
- Recipient is accountless at claim, later links an account, then recovers the
  space on another device.
- Account login rotates created-space custody but finds an invite seed that the
  native CLI cannot reissue; it reports the browser-only boundary and preserves
  the onboarding authority for retry.
- Revoked recipient retains local bytes and attempts local write, push, pull,
  or a new invite.
- `space rm` is interrupted between data removal and registry/binding cleanup.
- `--keep-data` site is later adopted under the same or a different valid name.

## Open questions and verification

- Define the precise local-write contract for a revoked joined space with an
  existing replica: readonly, writable-but-never-syncing, or explicit blocked.
- Add crash checkpoints to signed-in creation, link, account-space pull, join,
  local remove, and auto-sync.
- Verify `R2`/`R3`/`R4` status and recovery with two real repository actors.
- Verify browser home/navigation after CLI-authored view/home changes; headless
  `tonk render` alone does not prove route behavior.
- Run accountless claim → account link → second-device pull as one restart-aware
  journey, not only lower-layer authority assertions.
- Decide the local-write contract for an observer of a published space: today
  its writes stay on the device and its sync disc is the only signal.
- Surface a refused or failed publish; today it is only logged.
- Offer "make space public/private" in the palette only to whoever runs the
  space, and only the verb that applies.
- Confirm on a deployment that a first visit to a published space and a ticket
  link both render the space without a manual reload.

Source audit pinned to Tonk commit `a3f8670b1`.
Onboarding-account addendum pinned to Tonk commit `b564e83b1`.

Duplication source addendum pinned to `bd852af81`; post-rebase browser evidence
uses artifact `12b87892fca818d5` (2026-09-29).

Ticket links and public spaces addendum pinned to the commit that adds it, on
top of `3c83082`; running-product captures use a local debug artifact built
from that tree (2026-10-09).

Invitation-sender addendum accompanies the discovery and attribution changes
on base `3abfe85a8b` (2026-10-20); prior visual captures are unchanged.
