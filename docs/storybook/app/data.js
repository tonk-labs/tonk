window.STORYBOOK_DATA = {
  "auditCommit": "a3f8670b1",
  "bugs": [
    {
      "area": "CLI account login",
      "decision": "finish recovery contract",
      "id": "B-01",
      "severity": "high",
      "title": "CLI login recovery does not span every account boundary"
    },
    {
      "area": "Browser account creation",
      "decision": "fixed",
      "id": "B-02",
      "severity": "high",
      "title": "Duplicate-email account creation leaves an orphaned passkey"
    },
    {
      "area": "Browser account lifecycle",
      "decision": "fix or require restart reconciliation",
      "id": "B-04",
      "severity": "high",
      "title": "Busy account pages leave navigation links operational"
    },
    {
      "area": "Browser API/error UX",
      "decision": "fix",
      "id": "B-03",
      "severity": "medium",
      "title": "Browser account reads can hide service errors as JSON decoder errors"
    },
    {
      "area": "Activation page",
      "decision": "fix",
      "id": "B-05",
      "severity": "medium",
      "title": "Activation accepts concurrent duplicate submissions"
    },
    {
      "area": "Account and space membership",
      "decision": "fixed",
      "id": "B-07",
      "severity": "medium",
      "title": "Renamed account retains an old founder membership in a space"
    },
    {
      "area": "Space adoption and sync",
      "decision": "fixed in source",
      "id": "B-08",
      "severity": "high",
      "title": "Returning device cannot open a space with old branch facts"
    },
    {
      "area": "Space library upgrade",
      "decision": "fixed in source",
      "id": "B-09",
      "severity": "high",
      "title": "A release resets a space's home and name"
    },
    {
      "area": "Space sync",
      "decision": "fixed in source",
      "id": "B-10",
      "severity": "high",
      "title": "A page read before another device's change waits on the service, or fails offline"
    },
    {
      "area": "Space sync",
      "decision": "fixed in source",
      "id": "B-11",
      "severity": "high",
      "title": "A new space or an edit stays on the device that made it until the next edit"
    },
    {
      "area": "Notes",
      "decision": "fixed in source",
      "id": "B-12",
      "severity": "high",
      "title": "A note open in two tabs loses words typed in one of them"
    }
  ],
  "coverage": [
    {
      "document": "glossary.md",
      "status": "drafted"
    },
    {
      "document": "journey-catalog.md",
      "status": "drafted"
    },
    {
      "document": "bug-triage.md",
      "status": "drafted"
    },
    {
      "document": "foundations/state-model.md",
      "status": "drafted"
    },
    {
      "document": "foundations/coverage-model.md",
      "status": "drafted"
    },
    {
      "document": "accounts/lifecycle.md",
      "status": "drafted"
    },
    {
      "document": "accounts/browser-cli-handoff.md",
      "status": "drafted"
    },
    {
      "document": "accounts/authority-and-deletion.md",
      "status": "drafted"
    },
    {
      "document": "spaces/lifecycle-and-collaboration.md",
      "status": "drafted"
    },
    {
      "document": "cli/command-surface.md",
      "status": "drafted"
    },
    {
      "document": "ui/routing-and-runtime.md",
      "status": "drafted"
    },
    {
      "document": "cross-cutting/failure-and-recovery.md",
      "status": "drafted"
    },
    {
      "document": "verification/accounts.md",
      "status": "drafted"
    },
    {
      "document": "verification/cli-spaces-ui.md",
      "status": "drafted"
    },
    {
      "document": "screens.json",
      "status": "drafted"
    },
    {
      "document": "capture/README.md",
      "status": "drafted"
    },
    {
      "document": "app/index.html",
      "status": "drafted"
    }
  ],
  "journeys": [
    {
      "evidence": "Whole happy path in account_flow; one route unit test.",
      "gaps": "Mount failures, unsafe next, duplicated/malformed query, history/reload.",
      "group": "Accounts: browser lifecycle",
      "id": "ACCT-B01",
      "title": "Open /settings in the hub; /settings/link carries a terminal's request.",
      "variants": "Fresh, linked, add-account, revoke, delete, callback queries."
    },
    {
      "evidence": "Whole happy path plus DOM form tests; account-action presenter unit tests distinguish passkey cancellation, missing PRF support, and unavailable browser ceremonies.",
      "gaps": "Whole-browser passkey failure matrix, local save failure, remote timeout, response lost after commit, reload at every stage.",
      "group": "Accounts: browser lifecycle",
      "id": "ACCT-B02",
      "title": "Choose Create and create a fresh account/passkey.",
      "variants": "Root missing; provider-free root; add-account profile."
    },
    {
      "evidence": "Browser test expects zero credentials across a taken address and an edit to a free one; presenter tests cover lookup dispatch and account-options subscription failures.",
      "gaps": "Whole-browser lookup/subscription faults, restart and retry, concurrent availability race, local-root boundary.",
      "group": "Accounts: browser lifecycle",
      "id": "ACCT-B03",
      "title": "Enter an email and follow the ceremony it names.",
      "variants": "Address known, unknown, malformed, or the service unreachable."
    },
    {
      "evidence": "Presenter unit coverage prevents an unclassified service body from becoming activation-page copy.",
      "gaps": "Whole activation branches, duplicate click, reload, offline, malformed body, receipt-report failure.",
      "group": "Accounts: browser lifecycle",
      "id": "ACCT-B04",
      "title": "Receive and open the activation email link.",
      "variants": "Missing, damaged, valid, expired, already used link."
    },
    {
      "evidence": "Partial component logic; happy activation used by broader browser tests; presenter tests cover a failed activation watcher and resend fallback.",
      "gaps": "Whole-browser watcher failure, resend success/error/rate limit, stale email, Active idempotency, Suspended copy.",
      "group": "Accounts: browser lifecycle",
      "id": "ACCT-B05",
      "title": "See activation pending and resend an activation email.",
      "variants": "Customer absent, Registered, Active, Suspended, unreachable."
    },
    {
      "evidence": "Whole happy paths for local creation, activation, provider attachment, later sync.",
      "gaps": "Offline/reload between each stage, duplicate provisioning, suspended customer, lost activation receipt.",
      "group": "Accounts: browser lifecycle",
      "id": "ACCT-B06",
      "title": "Work locally before activation, then attach provider service.",
      "variants": "Local-only space; account ready/customer Registered; queued custody."
    },
    {
      "evidence": "Whole browser login is exercised by multi-device flows.",
      "gaps": "Wrong passkey, cancel, unknown account, link succeeds but local attach fails, hydration timeout/restart.",
      "group": "Accounts: browser lifecycle",
      "id": "ACCT-B07",
      "title": "Log in on a fresh browser/device with a synced passkey.",
      "variants": "Root missing; account ready/unhydrated/unconfigured; service online/offline."
    },
    {
      "evidence": "Whole real-browser regression; asserts one device row. Worker test: a space made while signed out is listed on the account's branch, re-rooted at the account, its seed sealed to the account, and the emptied workspace forgotten with its onboarding account retired; switching between two accounts carries nothing. Whole real-browser re-sign-in through another deployment: the space syncs to and is accepted by the account's deployment, and no signed-out workspace is left listed.",
      "gaps": "Offline logout, lost detach, reload during logout/login, concurrent revoke/delete, stale local grant, a seed that fails to move (the workspace stays, both listing the space), the passkey sign-back-in carry in a whole browser.",
      "group": "Accounts: browser lifecycle",
      "id": "ACCT-B08",
      "title": "Log out and sign back into the same account/profile; what was made or joined while signed out joins the account.",
      "variants": "Same root and server device row; local provider removed; spaces made or joined while signed out."
    },
    {
      "evidence": "Partial unit/flow logic.",
      "gaps": "Explicit refusal text, zero writes, recovery through Add profile, wrong-root concurrent tabs.",
      "group": "Accounts: browser lifecycle",
      "id": "ACCT-B09",
      "title": "Attempt login with a different account/root in a used profile.",
      "variants": "Provider-free old root; registered old account; fresh profile available."
    },
    {
      "evidence": "Whole happy path for two accounts and disjoint space lists.",
      "gaps": "Switch failure/reload, storage failure, deleted/revoked target, name collisions, rapid repeated switch.",
      "group": "Accounts: browser lifecycle",
      "id": "ACCT-B10",
      "title": "Add a second browser account/profile and switch between them.",
      "variants": "One/two accounts; disjoint and same-named spaces; one unavailable account."
    },
    {
      "evidence": "Browser regression navigates to settings before email confirmation, waits through the enrollment race, requires email-verification guidance, and keeps display-name editing disabled; partial rendering/status tests cover other states.",
      "gaps": "Full offline-to-online convergence, malformed descriptor, Suspended recovery, and service return after offline.",
      "group": "Accounts: browser lifecycle",
      "id": "ACCT-B11",
      "title": "Load settings when account state is unconfigured or unhydrated.",
      "variants": "I2, I3, provider online/offline."
    },
    {
      "evidence": "Partial DOM rendering; no journey fault injection.",
      "gaps": "Passkey facts remain available, email becomes unavailable, recovery and action gating.",
      "group": "Accounts: browser lifecycle",
      "id": "ACCT-B12",
      "title": "View customer/account facts while service is unavailable or suspended.",
      "variants": "C2, C3, CX; repository ready/unhydrated."
    },
    {
      "evidence": "Focused browser coverage proves Enter ends the edit through the existing change-save path and the unfocused field has no decorative cursor; pending-verification coverage proves the field remains disabled, and presenter unit tests mask transport details.",
      "gaps": "Ready-state remote reject/conflict, duplicate Enter+blur, response loss, second-device concurrent rename, restart.",
      "group": "Accounts: browser lifecycle",
      "id": "ACCT-B13",
      "title": "Change the account display name.",
      "variants": "Ready/unhydrated/revoked; Enter/blur; same/different value."
    },
    {
      "evidence": "Partial custody browser coverage plus presenter unit tests for cancellation, unsupported security capability, and unavailable browser integration. Worker: an added passkey is one /custody/add: the service writes its custody cell and then provisions its custody DID under the account, so a failed write leaves nothing provisioned and a new device can open the account with it; an account that is not activated is refused before the passkey is asked for, and nothing is queued.",
      "gaps": "Whole-browser proof that the added passkey alone opens the account on a fresh browser, duplicate credential, fact/publish failure, reload and retry.",
      "group": "Accounts: browser lifecycle",
      "id": "ACCT-B14",
      "title": "Add another passkey.",
      "variants": "Active customer; customer not yet activated; missing/legacy passkey metadata; PRF/cancel/error."
    },
    {
      "evidence": "Partial DOM rendering.",
      "gaps": "API non-2xx/malformed body, stale local facts, loading/reload accessibility.",
      "group": "Accounts: browser lifecycle",
      "id": "ACCT-B15",
      "title": "Inspect account summary and passkey facts.",
      "variants": "Service online/offline; metadata present/legacy; account unhydrated."
    },
    {
      "evidence": "Whole real-browser flow (it_sets_up_a_recovery_phrase_and_signs_in_with_it_in_a_fresh_browser) and the activation gate (it_offers_no_recovery_phrase_before_activation); worker authority tests refuse an unactivated account and a second phrase with nothing written, and the command refuses both before the passkey is asked for; access-service test provisions and publishes a phrase's cell and reads it back; identity tests for the BIP-39 encoding and the phrase custodian.",
      "gaps": "Passkey cancel and failure on the card, provisioning or publish failure after the words were shown, reload mid-card, the settings card after sync to another device.",
      "group": "Accounts: browser lifecycle",
      "id": "ACCT-B16",
      "title": "Set up the account's recovery phrase from settings: acknowledge it can never be revoked, write down (or copy) the 12 words the top document shows once in a centred dialog, enter three back, confirm with the passkey.",
      "variants": "Active customer with no phrase; customer not yet activated; a phrase already set up; passkey cancel/error."
    },
    {
      "evidence": "Whole real-browser sign-in reaching the same account root (it_sets_up_a_recovery_phrase_and_signs_in_with_it_in_a_fresh_browser); identity tests refuse a wrong word count, an unknown word and a bad checksum before anything is fetched; approval refuses a phrase that opens another account.",
      "gaps": "Whole-browser agent approval with the phrase, a phrase of another account at sign-in, sign-in before the phrase's cell is published.",
      "group": "Accounts: browser lifecycle",
      "id": "ACCT-B17",
      "title": "Sign in on a fresh browser with only the recovery phrase (\"use a recovery phrase instead\" under \"log in with passkey\", which widens the dialog and gives the words a field sized for twelve), and approve an agent, remove one or delete the account with the phrase on a browser holding no passkey.",
      "variants": "Fresh browser with no passkey; mistyped, unknown or reordered words; a phrase of another account; service offline."
    },
    {
      "evidence": "Partial unit/integration coverage.",
      "gaps": "Process output/exit/JSON for every state, offline guarantee, unsupported version/corruption.",
      "group": "Accounts: CLI and browser handoff",
      "id": "ACCT-C01",
      "title": "Run bare tonk account or account status.",
      "variants": "Root missing, unregistered, unconfigured, unhydrated, ready, malformed state."
    },
    {
      "evidence": "Loopback bridge contract tests, whole happy hybrid flows, and integration coverage for repeatable created/legacy space rotation.",
      "gaps": "Real Safari/Chrome/Firefox bridge pass, OS-open failure, callback collision, timeout, malformed callback, restart after every write, browser completion of deferred invite-seed rotation.",
      "group": "Accounts: CLI and browser handoff",
      "id": "ACCT-C02",
      "title": "Start tonk account login and approve in an already-linked browser.",
      "variants": "Default page; --via; --no-open; custom name; TTY/pipe; Safari cross-scheme warning; no onboarding state; onboarding-created/claimed and legacy spaces."
    },
    {
      "evidence": "Whole browser flow for registration before linking CLI.",
      "gaps": "Account ceremony failure while callback waits, reload losing callback query, different-account/profile choice.",
      "group": "Accounts: CLI and browser handoff",
      "id": "ACCT-C03",
      "title": "Start CLI login from an unlinked browser, create/login there, then approve.",
      "variants": "Fresh browser root missing/provider-free; activation pending/active."
    },
    {
      "evidence": "Whole real-browser decline flow.",
      "gaps": "Tab close, callback POST failure, repeat decline, CLI gone before decline, machine output.",
      "group": "Accounts: CLI and browser handoff",
      "id": "ACCT-C04",
      "title": "Decline a waiting CLI in the browser.",
      "variants": "Linked/unlinked browser; default/direct callback."
    },
    {
      "evidence": "Whole process test for SIGINT during callback wait.",
      "gaps": "SIGTERM/SIGHUP/terminal close; persisted session invariant; browser later posting to dead callback.",
      "group": "Accounts: CLI and browser handoff",
      "id": "ACCT-C05",
      "title": "Cancel CLI login with Ctrl-C before authorization.",
      "variants": "Callback bound; browser unopened/open; TTY/pipe."
    },
    {
      "evidence": "Existing process test explicitly expects a fresh callback before approval.",
      "gaps": "All post-approval crash points; decision whether declared pending states resume or are removed.",
      "group": "Accounts: CLI and browser handoff",
      "id": "ACCT-C06",
      "title": "Resume or restart CLI login after interruption/crash.",
      "variants": "Before approval; grant received; partial root/provider/session; hydration/push."
    },
    {
      "evidence": "Partial direct state check.",
      "gaps": "Process output, no browser open, no writes, concurrent logout/login.",
      "group": "Accounts: CLI and browser handoff",
      "id": "ACCT-C07",
      "title": "Attempt CLI login while an account is already active.",
      "variants": "Same account/different account; stale active state; provider offline."
    },
    {
      "evidence": "Partial account unit test for local preservation/idempotency.",
      "gaps": "Session transition owner tests, pending states, lock contention, crash, detach failure/retry, process output.",
      "group": "Accounts: CLI and browser handoff",
      "id": "ACCT-C08",
      "title": "Run tonk account logout.",
      "variants": "Active; pending; signed out; provider online/offline; concurrent account command."
    },
    {
      "evidence": "Partial account authority/state integration tests.",
      "gaps": "Process matrix and bounded timeout; retry after partial pull/mount/push.",
      "group": "Accounts: CLI and browser handoff",
      "id": "ACCT-C09",
      "title": "Run tonk account sync.",
      "variants": "Ready/unhydrated/unconfigured; offline/revoked/diverged."
    },
    {
      "evidence": "Partial account/device integration tests.",
      "gaps": "Empty/malformed account, pull timeout warning streams, stable JSON, concurrent revocation.",
      "group": "Accounts: CLI and browser handoff",
      "id": "ACCT-C10",
      "title": "List account devices in human or JSON output.",
      "variants": "Online/offline local facts; duplicate facts; self/other/revoked."
    },
    {
      "evidence": "Partial revoked_device integration; browser revokes CLI whole flow.",
      "gaps": "CLI process matrix, partial multi-service publish, retry/idempotency, local state after self-revoke.",
      "group": "Accounts: CLI and browser handoff",
      "id": "ACCT-C11",
      "title": "Revoke a device from the CLI.",
      "variants": "Self/other/already revoked/unknown DID; service online/offline."
    },
    {
      "evidence": "Partial URL construction and browser deletion flow.",
      "gaps": "Safe URL encoding/redirect, process exit/output, target changed before browser loads.",
      "group": "Accounts: CLI and browser handoff",
      "id": "ACCT-C12",
      "title": "Open account or hosted-space deletion from CLI.",
      "variants": "Browser opens/fails; --no-open; signed out; stale subject."
    },
    {
      "evidence": "Historical lower-layer evidence retained; new CLI refuses these entry points without mutation.",
      "gaps": "People and agents now use ACCT-C14.",
      "group": "Accounts: CLI and browser handoff",
      "id": "ACCT-C13",
      "title": "Retired: account-bound agent setup through join or browser-mediated connect.",
      "variants": "Old sharing/account handoffs and legacy resume metadata."
    },
    {
      "evidence": "Tool-only CLI routing/no-mutation, account-independence, credential isolation, worker explicit-space issuance, FAB source tests, two packaged whole-browser tool-connection journeys, and the existing packaged person-membership journey passed for Plan 005. Plan 007 adds passing mounted settings tests for confirmed-only grouping, named/legacy rows, inactive-row filtering, retry and account layout.",
      "gaps": "Profile switching while open, connect-dialog responsive/focus/reduced-motion inspection, published CLI/browser matrix, staging, Safari and global revocation propagation remain open. Settings desktop/narrow/dark, focus and reduced-motion checks passed for Plan 007.",
      "group": "Accounts: CLI and browser handoff",
      "id": "ACCT-C14",
      "title": "Choose **connect a tool**, run one-way tonk join without browser/account approval, optionally name the connection with --agent-name, and manage completed connections grouped by space in Settings; **invite someone** remains browser-only membership.",
      "variants": "Empty, same-account, unrelated-account, or malformed-legacy CLI; person link; repeated bearer holders; independent issuers/invites; fresh/returning space; profile/space switch; restart; offline or revoked authority."
    },
    {
      "evidence": "Worker unit and store tests for the request binding, grant install, and provisioning at the account's deployment; settings-element tests for the via pane (the answer waits for the bound display), the Option press on the account cell, and a web request's approval pane; dialog tests for the Tonk address it accepts; whole real-browser flow across two deployments with separate access services: sign in with no passkey screen between approving and the passkey, then a space made on the asking deployment provisions, pushes, and is recovered at home.",
      "gaps": "Asking browser reloaded or closed mid-approval, service worker restarted between ask and answer, a space created before the account's encryption key has synced in, revoking the asking browser from the approving one, an approving deployment older than the asking one.",
      "group": "Accounts: CLI and browser handoff",
      "id": "ACCT-C15",
      "title": "Sign a browser in through another deployment: Option+click \"add an account\" (or open /account?via) on a deployment that does not hold the account, name the Tonk that does, approve there with its passkey in one step (\"approve with passkey\" brings up the passkey), and come back signed in. /settings/link?via=<origin> asks for a named Tonk directly.",
      "variants": "Unlinked asking browser; asking branch already following an account; approve/decline; answer replayed, crafted, or late."
    },
    {
      "evidence": "Whole browser revoke-CLI flow; DOM list tests; presenter tests require response uncertainty to lead to refresh before retry.",
      "gaps": "Offline, partial service publish, reload, concurrent revoke.",
      "group": "Account authority and destructive actions",
      "id": "AUTH-01",
      "title": "View devices and revoke another device in browser settings.",
      "variants": "Self/other/unknown/already revoked; deep link."
    },
    {
      "evidence": "Partial handler/state logic.",
      "gaps": "Whole self-revoke and landing/recovery, local data boundaries, second device observation.",
      "group": "Account authority and destructive actions",
      "id": "AUTH-02",
      "title": "Revoke the current browser/device.",
      "variants": "Only device/multiple devices; other active profile; customer states."
    },
    {
      "evidence": "Partial unit logic and happy browser flow.",
      "gaps": "Cancel consumes query, reload, target disappears concurrently, safe profile switching.",
      "group": "Account authority and destructive actions",
      "id": "AUTH-03",
      "title": "Arrive through ?revoke=DID.",
      "variants": "Linked/unlinked browser; DID present/absent/stale/malformed."
    },
    {
      "evidence": "Partial deletion implementation and broader browser coverage.",
      "gaps": "Whole exact-scope deletion, no-passkey worker authorization, stale/changed plan, partial remote failure, retry.",
      "group": "Account authority and destructive actions",
      "id": "AUTH-04",
      "title": "Review and delete one owned hosted space.",
      "variants": "Owned/joined/unknown/already deleted; stale plan; customer unavailable."
    },
    {
      "evidence": "Whole browser account deletion/reuse-email flow; presenter tests say that passkey cancellation deleted nothing and reserve uncertain wording for request/response failures.",
      "gaps": "Whole-browser passkey denial, plan failure, response loss, partial space purge, restart, unrelated boundaries.",
      "group": "Account authority and destructive actions",
      "id": "AUTH-05",
      "title": "Review and delete the whole account.",
      "variants": "Zero/many owned spaces; joined spaces; multiple profiles/devices."
    },
    {
      "evidence": "Whole profile/email release path plus rotation unit behavior.",
      "gaps": "Offline reload, second device stale state, explicit status/error on next remote action.",
      "group": "Account authority and destructive actions",
      "id": "AUTH-06",
      "title": "Recover after account deletion.",
      "variants": "Deleted selected profile; another local profile; retained joined/local replicas."
    },
    {
      "evidence": "Broad process coverage in cli_space.",
      "gaps": "Locked/malformed registry, stable JSON version, concurrent registry mutation.",
      "group": "Spaces: local lifecycle and selection",
      "id": "SPACE-01",
      "title": "List spaces with human or JSON output.",
      "variants": "Empty; registered; missing data; unregistered site; account-listed remote copy."
    },
    {
      "evidence": "Broad cli_space and context tests.",
      "gaps": "CWD/binding changes during long command, malformed env, machine error contract.",
      "group": "Spaces: local lifecycle and selection",
      "id": "SPACE-02",
      "title": "Select a space via --space, environment, or nearest binding.",
      "variants": "All precedence levels; nested/stale/missing binding."
    },
    {
      "evidence": "Whole CLI process coverage; browser pre-activation flow covers local-first use, and a focused FABB browser regression keeps post-create renaming active through whitespace.",
      "gaps": "Crash between data/registry/binding, read-only/full disk, concurrent same name.",
      "group": "Spaces: local lifecycle and selection",
      "id": "SPACE-03",
      "title": "Create a new local-only space while signed out.",
      "variants": "Canonical/custom site; valid/invalid/colliding name."
    },
    {
      "evidence": "Partial authority and browser flows; the shared FABB rename regression proves internal whitespace does not commit early.",
      "gaps": "All service states, ownership transaction crash, lost response, retry without duplicate space.",
      "group": "Spaces: local lifecycle and selection",
      "id": "SPACE-04",
      "title": "Create an account-owned space while signed in.",
      "variants": "Customer Active/Registered/Suspended/offline; ready/unhydrated account."
    },
    {
      "evidence": "Partial CLI process/migration coverage.",
      "gaps": "Crash and concurrent adoption, wrong repository identity, read-only site.",
      "group": "Spaces: local lifecycle and selection",
      "id": "SPACE-05",
      "title": "Adopt an existing site with space new --site.",
      "variants": "Valid site; already registered; reserved canonical name; malformed/old data."
    },
    {
      "evidence": "Broad process coverage.",
      "gaps": "Concurrent binding writes, malformed registry, symlink/case/platform variants.",
      "group": "Spaces: local lifecycle and selection",
      "id": "SPACE-06",
      "title": "Bind a directory with space use; unbind it later.",
      "variants": "Parent/nested/exact/vanished path."
    },
    {
      "evidence": "Broad process coverage plus a whole-browser confirmation/removal regression covering modal focus, form submission, profile removal, and Hub disappearance.",
      "gaps": "Signal/crash during removal, failed partial filesystem delete, concurrent use/sync, unrelated-space browser boundary.",
      "group": "Spaces: local lifecycle and selection",
      "id": "SPACE-07",
      "title": "Remove a space locally with confirmation.",
      "variants": "CLI TTY/no TTY; browser keyboard/touch; yes/no; owned/listed/local-only; data missing."
    },
    {
      "evidence": "Whole process coverage.",
      "gaps": "Crash between unregister/report, concurrent adopt, account directory disagreement.",
      "group": "Spaces: local lifecycle and selection",
      "id": "SPACE-08",
      "title": "Unregister but retain data with space rm --keep-data.",
      "variants": "Canonical/custom site; re-adopt later; name reserved."
    },
    {
      "evidence": "Authoring/agents integration coverage.",
      "gaps": "Partial write/restart, invalid model, remote conflict, pipe/encoding/large file.",
      "group": "Spaces: local lifecycle and selection",
      "id": "SPACE-09",
      "title": "Set home concepts or read/write space AGENTS claim.",
      "variants": "Blank/existing home; notation/dry-run/no-sync; file/stdin."
    },
    {
      "evidence": "Native provider tests seed from a served document and refuse unusable seeds without creating a space; a whole-browser regression seeds a space from another origin through the real dialog and renders the included template, after a missing seed is refused in the dialog.",
      "gaps": "Sources that deny cross-origin reads, a seed whose apply fails after the pre-check, source updates, and the CLI space new --seed counterpart.",
      "group": "Spaces: local lifecycle and selection",
      "id": "SPACE-13",
      "title": "Create a space from the definitions at a URL by opening /seed/<url> and confirming the New-space dialog.",
      "variants": "Same-origin or cross-origin source that allows reading; source with !includes beside it; missing, non-https, redirecting, non-UTF-8, or unanalyzable source."
    },
    {
      "evidence": "Native snapshot, identity, metadata and command-containment tests; whole-browser menu/dialog/create/navigation regression.",
      "gaps": "Remote hydration, interrupted writes, response loss, concurrent deletion and account changes.",
      "group": "Spaces: local lifecycle and selection",
      "id": "SPACE-14",
      "title": "Duplicate a space from the Hub into a new identity.",
      "variants": "Available main content and blobs; missing or unreadable source; local-only or active account."
    },
    {
      "evidence": "Node coverage for remote metadata escaping and catalog retry; native command coverage for ordered required files and checksum refusal before creation; cross-origin browser regression for catalog retry, two-step modal, refusal/retry, single creation and copied home.",
      "gaps": "Upstream availability, interrupted writes, response loss after creation, account changes, hosted sync, and full interactions within every template.",
      "group": "Spaces: local lifecycle and selection",
      "id": "SPACE-15",
      "title": "Browse a live community catalog in Discover, inspect details and an expanded photo, then copy with a separate name/description modal.",
      "variants": "Catalog loading/failure/retry; empty or populated collection; details and photo; back from copy options; unavailable or changed source; retry; remote template home."
    },
    {
      "evidence": "Focused cache/authorization/fallback tests and a pre-rebase Chrome smoke check of automatic capture, decoded blurred cards, and zero mounted space frames in the Hub.",
      "gaps": "Browser coverage after the Discover rebase, other browsers, physical mobile performance, and complex media fidelity.",
      "group": "Spaces: local lifecycle and selection",
      "id": "SPACE-16",
      "title": "Recognize a visited home from its blurred Hub thumbnail.",
      "variants": "Unvisited/visited; unsupported view; cache miss/expiry; account switch; desktop/narrow."
    },
    {
      "evidence": "Native worker tests for the missing check, a tab's load through /transact making nothing, starting from main, empty or the remote's branch, and the profile-only command; a whole-browser regression drives the panel and asserts the space view renders on the new branch.",
      "gaps": "Remote-held branch and unreachable remote in a browser, the FABB on a non-main branch, refusals surfaced in the panel, branch listing and merge.",
      "group": "Spaces: local lifecycle and selection",
      "id": "SPACE-17",
      "title": "Open a branch of a space by URL (/space/{branch}@{did}), and make one the space lacks from the panel that offers \"branch off main\" or \"start empty\".",
      "variants": "Existing branch; missing branch on a space that is here; space still arriving; remote holding the branch; remote unreachable; invalid name."
    },
    {
      "evidence": "Eight space_link tests, including signer recovery and post-invite retry, plus authority/browser happy paths.",
      "gaps": "Crash/retry at every ownership/hosting/listing/upstream stage, partial remote commit, concurrent link.",
      "group": "Spaces: account directory, sync, and collaboration",
      "id": "SPACE-10",
      "title": "Link a local-only space to the active account.",
      "variants": "Signed out; same/different owner; creating profile absent with repository signer retained; same-owner retry after sharing; customer states; provider offline."
    },
    {
      "evidence": "Eleven account_spaces tests cover many list/pull cases; focused FABB query and browser-DOM frame regressions cover current directory rows, name mirrors, active exclusion, and vintage unnamed entries.",
      "gaps": "Process JSON/error matrix, concurrent rename/delete, corrupted local account branch, and whole-browser cross-device directory convergence.",
      "group": "Spaces: account directory, sync, and collaboration",
      "id": "SPACE-11",
      "title": "List spaces from the account directory in the CLI, Hub, or FABB.",
      "variants": "Empty; duplicate names; joined/owned; active space excluded; unreplicated target; offline cached; stale deletion."
    },
    {
      "evidence": "Broad account_spaces integration coverage.",
      "gaps": "Crash between fetch/site/registry, disk failure, concurrent pull, stale account fact.",
      "group": "Spaces: account directory, sync, and collaboration",
      "id": "SPACE-12",
      "title": "Pull an account space by name or subject.",
      "variants": "Unique/ambiguous/missing name; existing local name/subject; directory label that is not a local slug; offline/revoked."
    },
    {
      "evidence": "Broad sync/status tests.",
      "gaps": "Stable process output for all states, corrupt head, concurrent upstream move.",
      "group": "Spaces: account directory, sync, and collaboration",
      "id": "SYNC-01",
      "title": "Inspect status without mutating local main.",
      "variants": "No upstream/synced/ahead/behind/diverged/unreachable/revoked."
    },
    {
      "evidence": "Broad sync and access tests. Executed native worker/MCP regressions prove finite remote-write bursts settle after more than four refusals, same-artifact replicas converge, and sustained contention or an unknown publication outcome retains local state without repeating evaluation.",
      "gaps": "Whole CLI/browser journeys under these failures, device restart, and in-flight I/O deadlines; the 30-second retry admission window is not a hard request timeout.",
      "group": "Spaces: account directory, sync, and collaboration",
      "id": "SYNC-02",
      "title": "Push local main.",
      "variants": "R0–R6; account customer states; invite authority."
    },
    {
      "evidence": "Broad sync tests.",
      "gaps": "Crash after fetch/before ref update, concurrent local write, explicit divergence recovery.",
      "group": "Spaces: account directory, sync, and collaboration",
      "id": "SYNC-03",
      "title": "Pull upstream main.",
      "variants": "R0–R6; dirty/ahead/diverged; remote changes during fetch."
    },
    {
      "evidence": "Data verb and sync integration coverage. Native worker processes now verify one committing evaluation through publication retries, immediate stop on unavailable publication or a lost accepted response, and retained-state refusal of another write. A separate 30-operation native reliability workload verifies independently read fields and concurrent-writer convergence.",
      "gaps": "Whole CLI/browser command × all remote states, device/process loss, and explicit retained-publication recovery; native evidence does not establish hosted runtime behavior.",
      "group": "Spaces: account directory, sync, and collaboration",
      "id": "SYNC-04",
      "title": "Auto-pull/write/auto-push around a write.",
      "variants": "--dry-run, --no-sync, TONK_NO_SYNC, offline, conflict."
    },
    {
      "evidence": "Broad invite/integration coverage; worker and CLI tests mint ticket links and claim them back; whole real-browser share tests copy a ticket link from the FABB and from the sign-up ceremony.",
      "gaps": "Shortcut timeout/malformed answer, lost push, stable URL privacy, concurrent revoke, a ticket write that lands after the link was handed out.",
      "group": "Spaces: account directory, sync, and collaboration",
      "id": "COLLAB-01",
      "title": "Mint an audience-open invite: a ticket link, /space/{did}#{seed}, whose chain the space keeps as the link key's ticket.",
      "variants": "Zero/one/many remotes; service keeps tickets or not (falls back to the access= link); explicit --base-url on or off the remote's origin; shortening on/off/offline; upstream states."
    },
    {
      "evidence": "Native production HTTP/worker email flow, four service tests and desktop retry/account isolation tests pass. Browser evidence is tracked in the email invitation plan.",
      "gaps": "Production mail delivery, cross-device recovery, sender cancellation UI, and invitation-record retention policy.",
      "group": "Spaces: account directory, sync, and collaboration",
      "id": "COLLAB-02",
      "title": "Mint a recipient-root invite, or email an unregistered recipient through signup and confirmation.",
      "variants": "Valid/wrong DID; absent/pending/active email; selected account and space; retry/restart/expiry."
    },
    {
      "evidence": "Join, profile, and authority tests; accountless claim terminates at the onboarding account and remains usable after account union.",
      "gaps": "Process error matrix, crash between claim and registration, response loss, concurrent claim, browser-only invite-seed rotation after native login.",
      "group": "Spaces: account directory, sync, and collaboration",
      "id": "COLLAB-03",
      "title": "Join or claim an invite into a named space, including opening a ticket link, which claims the link key's ticket with /use/get/ticket/claim before joining.",
      "variants": "Fresh/existing name; remote/no remote; access= or ticket link; raw or percent-encoded DID; ticket taken back; malformed/expired/revoked/already claimed; no passkey account."
    },
    {
      "evidence": "Invite revocation integration and real-browser access cutoff.",
      "gaps": "Multi-remote partial publish, later reconnection, local-write semantics, idempotent revoke.",
      "group": "Spaces: account directory, sync, and collaboration",
      "id": "COLLAB-04",
      "title": "Revoke an invite and observe access loss.",
      "variants": "Before/after claim; local replica; online/offline recipient; several remotes."
    },
    {
      "evidence": "Whole integration/browser flow exists for claim retention and backup.",
      "gaps": "Restart at each retention/push stage, duplicate claims, different-root account attempt.",
      "group": "Spaces: account directory, sync, and collaboration",
      "id": "COLLAB-05",
      "title": "Claim while accountless, later add an account, recover on another device.",
      "variants": "Provider-free root; customer activation states; second device."
    },
    {
      "evidence": "Worker test publishes, reads the public ticket, unpublishes and finds it taken back and revoked; palette lowering tests; whole real-browser test publishes from the FABB and unpublishes from the palette.",
      "gaps": "A refused or failed publish is only logged; the palette offers both verbs to everyone on every space; partial unpublish (ticket withdrawn, revocation lost); concurrent publish from two devices.",
      "group": "Spaces: account directory, sync, and collaboration",
      "id": "COLLAB-06",
      "title": "Make a space public, and private again, from the FABB or the command palette.",
      "variants": "Founder/admin (offered) or member/reader (not offered); already public/private; account not hosting the space; service refuses; palette on the space's page or elsewhere (space named)."
    },
    {
      "evidence": "Worker test: a fresh device claims the public ticket and replicates, from the bare address and from a percent-encoded notebook route; a newcomer after unpublish gets Private from either, the earlier reader's pull is refused as Revoked. Access-service tests: the ticket's holder and its delegate claim it; any other principal is refused as InvalidAudience. Whole real-browser test: an encoded-address visitor sees the space itself rendered (not only the FABB) with the half-filled observer disc and no share link, without a reload; the next visitor after unpublish sees the private wall. The test checks the space renders in the same document, with no reload; it fails on a build whose join leaves the waiting view on its loading state.",
      "gaps": "Readers can still write locally (never synced); a deployment pass on the preview; offline first visit; a reader later invited as a member.",
      "group": "Spaces: account directory, sync, and collaboration",
      "id": "COLLAB-07",
      "title": "Open a published space from its address, bare or a link into one of its pages, as an observer, and meet the private wall once it is unpublished.",
      "variants": "Fresh or returning visitor; no account or an account; raw or percent-encoded DID (a normalizing deployment redirects to the encoded form); the bare address or a route of the space (/space/{did}/notebook/…); already a member; space unpublished before or after the first visit."
    },
    {
      "evidence": "Local Hub browser test covers reload, pending requests, replacement and retained membership.",
      "gaps": "Hosted deployment and concurrent inviter devices in a browser.",
      "group": "Spaces: account directory, sync, and collaboration",
      "id": "COLLAB-08",
      "title": "Copy and replace a personal space link from Hub Sharing.",
      "variants": "Inviter present or away, existing grant or new request."
    },
    {
      "evidence": "Strong authoring/process coverage.",
      "gaps": "Concurrent definition, remote conflict, malformed Unicode/large schema, crash after commit.",
      "group": "Authoring, data, rendering, and transfer",
      "id": "DATA-01",
      "title": "Define/list a concept.",
      "variants": "Empty/existing name; field types/cardinality; notation/dry-run/sync."
    },
    {
      "evidence": "Strong authoring/render coverage, including reported anchor/entity identity and pre-write anchor rejection; a standard-library contract keeps machine instructions inside the blank-space prompt's copy action.",
      "gaps": "Template read failure, atomic home replacement under sync failure, route visibility and real clipboard behavior in a browser.",
      "group": "Authoring, data, rendering, and transfer",
      "id": "DATA-02",
      "title": "Define/list a detail, directory, label, or title view.",
      "variants": "Inline/file template; explicit/default anchor; entity-like anchor; blank/existing home; --home."
    },
    {
      "evidence": "Strong data_verbs coverage.",
      "gaps": "Pipe/TTY distinctions, concurrent supersede, response loss after push.",
      "group": "Authoring, data, rendering, and transfer",
      "id": "DATA-03",
      "title": "Assert a new entity through schema-derived flags.",
      "variants": "Required/optional/many fields; help; notation/dry-run/no-sync/quiet."
    },
    {
      "evidence": "Strong data verb coverage.",
      "gaps": "Multi-writer conflict, auto-sync partial failure, durable no-op invariant.",
      "group": "Authoring, data, rendering, and transfer",
      "id": "DATA-04",
      "title": "Update an existing entity.",
      "variants": "Bookmark/URI; same values no-op; wrong concept; missing entity."
    },
    {
      "evidence": "Strong data/schema coverage.",
      "gaps": "Huge output/broken pipe, concurrent write consistency, stable JSON compatibility.",
      "group": "Authoring, data, rendering, and transfer",
      "id": "DATA-05",
      "title": "Query a concept.",
      "variants": "Empty/many/malformed schema; human/JSON; offline."
    },
    {
      "evidence": "Strong data verb coverage.",
      "gaps": "Already retracted, concurrent assertion, push failure/retry, value-level limitation copy.",
      "group": "Authoring, data, rendering, and transfer",
      "id": "DATA-06",
      "title": "Retract one field or an entire instance.",
      "variants": "One/many cardinality; notation/dry-run/no-sync/quiet."
    },
    {
      "evidence": "Strong notation/site coverage.",
      "gaps": "Broken pipe, signal during eval/sync, huge input, file mutation mid-read.",
      "group": "Authoring, data, rendering, and transfer",
      "id": "DATA-07",
      "title": "Evaluate notation from inline text, file, explicit -, or piped stdin.",
      "variants": "Query/write/mixed; JSON/quiet/home/dry-run/no-sync; file-relative !include (inline/stdin refuse it)."
    },
    {
      "evidence": "Listing/schema tests.",
      "gaps": "Stable error/output matrix, huge values/broken pipe, concurrent schema change.",
      "group": "Authoring, data, rendering, and transfer",
      "id": "DATA-08",
      "title": "Show schema, concept, entity, or view.",
      "variants": "Missing/ambiguous names; JSON/notation/human."
    },
    {
      "evidence": "Ten render integration tests cover ordered multi-view siblings and frame-wide portal mode.",
      "gaps": "Atomic output file, broken pipe, real-browser parity, concurrent source change.",
      "group": "Authoring, data, rendering, and transfer",
      "id": "DATA-09",
      "title": "Render a route to stdout or a file.",
      "variants": "Directory/detail/explicit view; zero/one/many matching views; mixed portal types; missing fields/view; output path errors."
    },
    {
      "evidence": "Ten blob integration tests.",
      "gaps": "Large stream/disk full, signal, content changed mid-read, broken pipe.",
      "group": "Authoring, data, rendering, and transfer",
      "id": "DATA-10",
      "title": "Add/list/read a content-addressed blob.",
      "variants": "Inferred/explicit type; dry-run; missing/corrupt file/blob; stdout pipe."
    },
    {
      "evidence": "Transfer integration tests.",
      "gaps": "Atomic output/import, partial row failure/retry, escaping/large file, concurrent branch.",
      "group": "Authoring, data, rendering, and transfer",
      "id": "DATA-11",
      "title": "Export or import CSV.",
      "variants": "stdout/file; branch; empty/malformed/duplicate rows; write flags."
    },
    {
      "evidence": "Seventeen authoring integration tests against a real branch, thirty-six browser tests of the runtime, four full-stack wasm tests through the real host.",
      "gaps": "Malformed method source, a tag another module already defined, a definition swapped while instances are live in several open tabs.",
      "group": "Authoring, data, rendering, and transfer",
      "id": "DATA-12",
      "title": "Define a custom element and have the browser resolve it on use.",
      "variants": "List/empty; inline/file method source; attribute defaults; re-authoring one method or one default; notation; write flags."
    },
    {
      "evidence": "Log and restore integration tests; process journey history_checkout_persists_selection_and_keeps_main_intact covers dry-run, persistent selection, query/write/export/status, preserved main and rejected switch.",
      "gaps": "Termination between branch creation and selection; disk-full retention; concurrent switch after planning.",
      "group": "Authoring, data, rendering, and transfer",
      "id": "DATA-13",
      "title": "Inspect history and check out a saved revision on a new local branch.",
      "variants": "Revision/concept/entity filters; JSON; dry-run; saved/missing snapshot; current revision; branch list/switch; restart."
    },
    {
      "evidence": "Parser/unit and process coverage.",
      "gaps": "Snapshot of every help route, width/color/broken pipe, hidden-command discoverability.",
      "group": "CLI setup and maintenance",
      "id": "CLI-01",
      "title": "Ask for index, command help, all commands, or guides.",
      "variants": "TTY/pipe; known/unknown command/guide; dynamic concept help."
    },
    {
      "evidence": "Partial output tests.",
      "gaps": "One stable exit-code/stream taxonomy across every command family.",
      "group": "CLI setup and maintenance",
      "id": "CLI-02",
      "title": "Receive a usage or runtime error.",
      "variants": "Human/verbose; JSON-capable command; TTY/pipe."
    },
    {
      "evidence": "Remote/sync/invite tests.",
      "gaps": "Concurrent mutation, partial meta-branch write, wrong origin, JSON matrix.",
      "group": "CLI setup and maintenance",
      "id": "CLI-03",
      "title": "Add/list/select a remote and upstream.",
      "variants": "Zero/one/many remotes; invalid URL/DID/name; existing upstream."
    },
    {
      "evidence": "Partial identity/profile tests.",
      "gaps": "Process-level destructive boundaries, recovery/redelegation guidance, read-only state.",
      "group": "CLI setup and maintenance",
      "id": "CLI-04",
      "title": "Inspect or reset the local identity.",
      "variants": "Missing/existing profile; spaces/accounts present; confirmation expectations."
    },
    {
      "evidence": "Live migration tests.",
      "gaps": "Crash/restart, partial copy cleanup, permissions, concurrent writer.",
      "group": "CLI setup and maintenance",
      "id": "CLI-05",
      "title": "Migrate a carry directory.",
      "variants": "Found/not found; copy/move; cross-filesystem; destination exists."
    },
    {
      "evidence": "Authority migration tests.",
      "gaps": "Crash at each drain/retain stage, duplicate run, corrupt delegation, push failure.",
      "group": "CLI setup and maintenance",
      "id": "CLI-06",
      "title": "Migrate legacy account delegations.",
      "variants": "Empty/partial/already migrated; offline account; many spaces."
    },
    {
      "evidence": "Three telemetry integration tests.",
      "gaps": "Complete precedence, malformed state, stable privacy output, concurrent write.",
      "group": "CLI setup and maintenance",
      "id": "CLI-07",
      "title": "Inspect/toggle telemetry.",
      "variants": "default/env/DNT/persisted; on/off/status; write failure."
    },
    {
      "evidence": "Nine integration plus source unit tests.",
      "gaps": "Full process restart/swap rollback, interrupted download, platform/deployment smoke.",
      "group": "CLI setup and maintenance",
      "id": "CLI-08",
      "title": "Update the binary or change background-check setting.",
      "variants": "install script/npm/nix; newer/current; network/error/signature/swap failure."
    },
    {
      "evidence": "Partial deployment and broad E2E setup; first-root welcome seeding/return-to-Hub browser regression plus worker concurrency/resume tests.",
      "gaps": "Explicit boot state machine, update/reload failure, accessibility, recovery from stale assets.",
      "group": "Browser shell and runtime",
      "id": "UI-01",
      "title": "Boot the browser shell and mount the current route.",
      "variants": "First install/return; SW controlled/not controlled/updating; offline/cache corrupt."
    },
    {
      "evidence": "Partial route unit + account browser test.",
      "gaps": "Real mount assertions for every family, malformed URL, history back/forward.",
      "group": "Browser shell and runtime",
      "id": "UI-02",
      "title": "Route /settings*, /activate*, or content through the correct top-level surface.",
      "variants": "Canonical/legacy/unknown/deep route; query/hash."
    },
    {
      "evidence": "Partial account_gate test and broader browser flows.",
      "gaps": "Full state matrix, offline local-first guarantee, gate recovery without reload.",
      "group": "Browser shell and runtime",
      "id": "UI-03",
      "title": "Pass account gating and enter local Hub/content.",
      "variants": "Root missing/provider-free/registered; customer states; revoked."
    },
    {
      "evidence": "Rendering/portal coverage, inspector renderer tests, some E2E paths, and structural coverage for the actionable Tonk edge wall on an absent-space route.",
      "gaps": "Top-level real-browser route matrix, configured-upstream probe, and interactive behavior beyond headless render.",
      "group": "Browser shell and runtime",
      "id": "UI-04",
      "title": "Open a space home, explicit rendered route, or /inspector.",
      "variants": "Blank/configured home; missing view/entity; local/remote; unauthorized; named-space/profile inspector."
    },
    {
      "evidence": "Deployment test, build checks, Doctor Node contracts and isolated Chrome fixtures; see Doctor diagnostics.",
      "gaps": "Full installed-worker update/unregister preservation, real account APIs, Safari and hosted recovery.",
      "group": "Browser shell and runtime",
      "id": "UI-05",
      "title": "Recover from service-worker or deployment failure; inspect /doctor and copy an agent debug bundle.",
      "variants": "Missing env, wrong origins/DIDs, worker exception, stale cache, no controller, unavailable clipboard."
    },
    {
      "evidence": "Route tests through /transact + /query with the palette's claim shape: a followed rename is answered, a refused one fails with why, a later command keeps the first, an unstamped command leaves no invocation; schema tests that core.yaml and profile.yaml declare the same invocation block and every attribute; markup test for the bar's status slot; library lowering test for tasks.yaml; a manual Playwright run against the PR preview (WEB-19).",
      "gaps": "No committed real-browser test drives the palette's status line or /console/tasks; invocations never expire and a worker restart forgets them rather than marking them aborted; commands run on the profile are not listed in a space's console.",
      "group": "Browser shell and runtime",
      "id": "UI-06",
      "title": "Run a command from the command palette and see what became of it: the bar says it is working, then done, failed with why, or that nothing handled it; a space with the tasks component lists its recent commands at /console/tasks.",
      "variants": "Provider succeeds/fails/reports progress; rule-handled (notebook retitle); nothing handles it; palette on a space page or the hub."
    },
    {
      "evidence": "Partial: native tests of what counts as a newer format in the reactor, worker, join and CLI; browser tests of the notice and of guest requests held for a waiting worker; Node contracts of the failure page and of the hold's end; a manual two-device run against a build on the newer format.",
      "gaps": "No committed test drives two builds end to end; an update asked for while another tab is mid-save; Safari.",
      "group": "Browser shell and runtime",
      "id": "UI-07",
      "title": "Learn that a newer version of Tonk moved a space, an account or this device to a format this version cannot read, and update.",
      "variants": "Space held here/never opened here/joined by link; account moved; the app itself put back to an older version; notice closed; update waiting behind an old worker; CLI on the same space."
    }
  ],
  "schemaVersion": 1,
  "screens": [
    {
      "area": "Hub",
      "artifact": "app/screens/web-01-first-boot.png",
      "capture": "running product",
      "id": "WEB-01",
      "journey_ids": [
        "UI-01",
        "UI-03"
      ],
      "name": "First boot and empty Hub",
      "source_paths": [
        "rust/tonk-ui/index.html",
        "rust/tonk-ui/src/bin/ui.rs"
      ],
      "status": "captured",
      "summary": "The browser shell starts, establishes its local profile, and presents the empty space directory.",
      "surface": "browser"
    },
    {
      "area": "Hub",
      "artifact": "app/screens/web-02-space-directory.png",
      "capture": "running product",
      "id": "WEB-02",
      "journey_ids": [
        "SPACE-01",
        "SPACE-03",
        "SPACE-04",
        "SPACE-05",
        "SPACE-06",
        "SPACE-07",
        "SPACE-08",
        "SPACE-13",
        "SPACE-14",
        "SPACE-15",
        "SPACE-16",
        "UI-04",
        "COLLAB-02",
        "COLLAB-08"
      ],
      "name": "Space directory",
      "source_paths": [
        "rust/tonk-ui/src/bin/ui.rs",
        "rust/tonk-ui/styles.css",
        "rust/tonk-fab/src/markup.rs",
        "rust/tonk-core/assets/library/profile.yaml",
        "rust/tonk-worker/src/router/repository/duplication.rs"
      ],
      "status": "captured",
      "summary": "The Hub lists local, owned, and joined spaces and offers create, duplicate, and Discover template-copy actions. Visited homes can show cached blurred thumbnails without opening spaces from the Hub. Expand a space to manage Members, Sharing and Settings, including personal links. The screenshot predates these controls, duplication, Discover and real previews.",
      "surface": "browser"
    },
    {
      "area": "Spaces",
      "artifact": "app/screens/web-03-space-home.png",
      "capture": "running product",
      "id": "WEB-03",
      "journey_ids": [
        "ACCT-C13",
        "ACCT-C14",
        "SPACE-09",
        "DATA-02",
        "DATA-09",
        "UI-04",
        "SPACE-17"
      ],
      "name": "Space home",
      "source_paths": [
        "rust/tonk-ui/src/bin/ui.rs",
        "rust/tonk-ui/styles.css",
        "rust/tonk-portal/src/site.rs",
        "rust/tonk-fab/src/markup.rs"
      ],
      "status": "captured",
      "summary": "A selected space renders its configured home with the floating action bar available over the content.",
      "surface": "browser"
    },
    {
      "area": "Spaces",
      "artifact": "app/screens/web-04-space-actions.png",
      "capture": "running product",
      "id": "WEB-04",
      "journey_ids": [
        "ACCT-C14",
        "SPACE-06",
        "SYNC-01",
        "SYNC-02",
        "SYNC-03",
        "SYNC-04",
        "COLLAB-01",
        "CLI-03"
      ],
      "name": "Space actions and attached panels",
      "source_paths": [
        "rust/tonk-ui/src/bin/ui.rs",
        "rust/tonk-fab/src/markup.rs",
        "rust/tonk-fab/src/bar.rs",
        "rust/tonk-fab/src/tool_connection.rs",
        "rust/tonk-fab/src/agent_panel.rs",
        "rust/tonk-fab/src/member_roster.rs",
        "rust/tonk-fab/src/skin.rs"
      ],
      "status": "captured",
      "summary": "The v0.17 floating action bar names the current space and separates person invitations from scoped tool connections alongside share, members, and Tonk-home actions.",
      "surface": "browser"
    },
    {
      "area": "Collaboration",
      "artifact": "app/screens/web-05-join-share.png",
      "capture": "running product",
      "id": "WEB-05",
      "journey_ids": [
        "COLLAB-01",
        "COLLAB-02",
        "COLLAB-03",
        "COLLAB-04",
        "COLLAB-05"
      ],
      "name": "Share and contained account tasks",
      "source_paths": [
        "rust/tonk-ui/src/bin/ui.rs",
        "rust/tonk-ui/src/fabb_task.rs",
        "rust/tonk-fab/src/contained_tasks.rs",
        "rust/tonk-fab/src/trusted_tasks.rs",
        "rust/tonk-fab/src/share.rs",
        "rust/tonk-portal/src/task.rs"
      ],
      "status": "captured",
      "summary": "Share, sync repair, activation, and account-required states stay attached to the originating FABB or replace it through one trusted contained task without leaving the space.",
      "surface": "browser"
    },
    {
      "area": "Recovery",
      "artifact": "app/screens/web-06-runtime-failure.png",
      "capture": "running product",
      "id": "WEB-06",
      "journey_ids": [
        "UI-02",
        "UI-05"
      ],
      "name": "Invalid space route",
      "source_paths": [
        "rust/tonk-ui/index.html",
        "rust/tonk-ui/assets/boot-progress.mjs",
        "rust/tonk-ui/src/bin/ui.rs"
      ],
      "status": "captured",
      "summary": "The running shell keeps an invalid space identifier visible as a configuration error instead of silently returning to the Hub.",
      "surface": "browser"
    },
    {
      "area": "Accounts",
      "artifact": "app/screens/web-07-account-choice.png",
      "capture": "running product",
      "id": "WEB-07",
      "journey_ids": [
        "ACCT-B01",
        "ACCT-B02",
        "ACCT-B03",
        "ACCT-B09",
        "ACCT-B10"
      ],
      "name": "Account choice",
      "source_paths": [
        "rust/tonk-ui/src/register_dialog.rs",
        "rust/tonk-ui/styles.css",
        "rust/tonk-ui/src/account_flow.rs"
      ],
      "status": "captured",
      "summary": "A provider-free profile can create an account, log in, choose a browser profile, or return to local Tonk.",
      "surface": "browser"
    },
    {
      "area": "Accounts",
      "artifact": "app/screens/web-08-account-create.png",
      "capture": "running product",
      "id": "WEB-08",
      "journey_ids": [
        "ACCT-B02",
        "ACCT-B05",
        "ACCT-B06",
        "ACCT-B07",
        "ACCT-B17"
      ],
      "name": "Create account",
      "source_paths": [
        "rust/tonk-ui/src/register_dialog.rs",
        "rust/tonk-ui/styles.css",
        "rust/tonk-ui/src/account_flow.rs"
      ],
      "status": "captured",
      "summary": "The account creation form collects an email and turns passkey cancellation, unsupported authenticators, and remote failures into distinct recovery steps.",
      "surface": "browser"
    },
    {
      "area": "Accounts",
      "artifact": "app/screens/web-09-account-login.png",
      "capture": "running product",
      "id": "WEB-09",
      "journey_ids": [
        "ACCT-B03",
        "ACCT-B08",
        "ACCT-B09"
      ],
      "name": "Log in with a passkey",
      "source_paths": [
        "rust/tonk-ui/src/register_dialog.rs",
        "rust/tonk-ui/styles.css",
        "rust/tonk-ui/src/account_flow.rs"
      ],
      "status": "captured",
      "summary": "The browser explains that a passkey ceremony will select the existing account before linking this profile.",
      "surface": "browser"
    },
    {
      "area": "Accounts",
      "artifact": "app/screens/web-10-cli-handoff.png",
      "capture": "production-source fixture",
      "id": "WEB-10",
      "journey_ids": [
        "ACCT-C02",
        "ACCT-C03",
        "ACCT-C04",
        "ACCT-C05",
        "ACCT-C06",
        "ACCT-C15"
      ],
      "name": "Tonk connection approval",
      "source_paths": [
        "rust/tonk-core/assets/library/profile.yaml",
        "rust/tonk-ui/styles.css",
        "rust/tonk-cli/src/account.rs"
      ],
      "status": "captured",
      "summary": "The browser shows the Tonk connection name and granting account email, explains full-account access, and offers decline or passkey approval. Device IDs and callback destinations stay internal.",
      "surface": "browser"
    },
    {
      "area": "Accounts",
      "artifact": "app/screens/web-11-account-settings.png",
      "capture": "production-source fixture",
      "id": "WEB-11",
      "journey_ids": [
        "ACCT-B04",
        "ACCT-B11",
        "ACCT-B12",
        "ACCT-B13",
        "ACCT-B14",
        "ACCT-B15",
        "ACCT-B16"
      ],
      "name": "Account settings",
      "source_paths": [
        "rust/tonk-core/assets/library/profile.yaml",
        "rust/tonk-ui/styles.css",
        "rust/tonk-ui/src/custody_relay.rs"
      ],
      "status": "captured",
      "summary": "Account facts and management stay visible while pending email confirmation is named directly and authoritative edits remain disabled until account state is ready.",
      "surface": "browser"
    },
    {
      "area": "Accounts",
      "artifact": "app/screens/web-12-devices.png",
      "capture": "production-source fixture",
      "id": "WEB-12",
      "journey_ids": [
        "ACCT-B04",
        "ACCT-B14",
        "ACCT-B15",
        "AUTH-01",
        "AUTH-02",
        "AUTH-03"
      ],
      "name": "Devices and revocation",
      "source_paths": [
        "rust/tonk-core/assets/library/profile.yaml",
        "rust/tonk-ui/styles.css"
      ],
      "status": "captured",
      "summary": "The devices panel identifies this device, confirms revocation, and requires a refresh before retry when the result cannot be confirmed.",
      "surface": "browser"
    },
    {
      "area": "Destructive actions",
      "artifact": "app/screens/web-13-deletion-review.png",
      "capture": "production-source fixture",
      "id": "WEB-13",
      "journey_ids": [
        "AUTH-04",
        "AUTH-05",
        "AUTH-06"
      ],
      "name": "Deletion review",
      "source_paths": [
        "rust/tonk-core/assets/library/profile.yaml",
        "rust/tonk-ui/styles.css"
      ],
      "status": "captured",
      "summary": "The destructive confirmation enumerates exact scope, says when cancellation changed nothing, and treats a lost result as uncertain before retry.",
      "surface": "browser"
    },
    {
      "area": "Activation",
      "artifact": "app/screens/web-14-activation-confirm.png",
      "capture": "production-source fixture",
      "id": "WEB-14",
      "journey_ids": [
        "ACCT-B04",
        "ACCT-B06",
        "ACCT-B07"
      ],
      "name": "Activate account",
      "source_paths": [
        "rust/tonk-ui/src/activate.html",
        "rust/tonk-ui/src/account.css",
        "rust/tonk-ui/src/activate.rs"
      ],
      "status": "captured",
      "summary": "An emailed activation link can be accepted on any device; damaged, expired, offline, and unknown failures each lead to a safe next step.",
      "surface": "browser"
    },
    {
      "area": "Activation",
      "artifact": "app/screens/web-15-activation-result.png",
      "capture": "production-source fixture",
      "id": "WEB-15",
      "journey_ids": [
        "ACCT-B04",
        "ACCT-B06",
        "ACCT-B07"
      ],
      "name": "Activation result",
      "source_paths": [
        "rust/tonk-ui/src/activate.html",
        "rust/tonk-ui/src/account.css",
        "rust/tonk-ui/src/activate.rs"
      ],
      "status": "captured",
      "summary": "Successful and failed activation settle explicitly without exposing service response bodies, routes, or HTTP details.",
      "surface": "browser"
    },
    {
      "area": "Space",
      "artifact": "app/screens/web-16-make-space-public.png",
      "capture": "running product",
      "id": "WEB-16",
      "journey_ids": [
        "COLLAB-06"
      ],
      "name": "Make space public",
      "source_paths": [
        "rust/tonk-fab/src/markup.rs",
        "rust/tonk-fab/src/bar.rs",
        "rust/tonk-fab/src/skin.rs",
        "rust/tonk-fab/src/publication.rs",
        "rust/tonk-worker/src/router/publication.rs"
      ],
      "status": "captured",
      "summary": "The owner's FABB menu on a private space offers \"make space public\" beside sharing; once public it offers \"make space private\" instead. Only whoever runs the space sees either.",
      "surface": "browser"
    },
    {
      "area": "Space",
      "artifact": "app/screens/web-17-observing-public-space.png",
      "capture": "running product",
      "id": "WEB-17",
      "journey_ids": [
        "COLLAB-03",
        "COLLAB-07"
      ],
      "name": "Observing a public space",
      "source_paths": [
        "rust/tonk-fab/src/markup.rs",
        "rust/tonk-fab/src/bar.rs",
        "rust/tonk-fab/src/skin.rs",
        "rust/tonk-fab/src/member_roster.rs",
        "rust/tonk-worker/src/router/join.rs"
      ],
      "status": "captured",
      "summary": "A visitor with no invite opens a published space's address and reads it as an observer: the space renders without a reload, the sync disc is half filled (read-only), and no share or agent link is offered.",
      "surface": "browser"
    },
    {
      "area": "Space",
      "artifact": "app/screens/web-18-space-is-private.png",
      "capture": "running product",
      "id": "WEB-18",
      "journey_ids": [
        "COLLAB-01",
        "COLLAB-07"
      ],
      "name": "This space is private",
      "source_paths": [
        "rust/tonk-core/assets/library/profile.yaml",
        "rust/tonk-worker/src/router/join.rs"
      ],
      "status": "captured",
      "summary": "Opening a space's address with no access of one's own, when the space keeps no public ticket (never published, or made private again), ends on the private wall rather than a failure.",
      "surface": "browser"
    },
    {
      "area": "Spaces",
      "artifact": "app/screens/web-19-command-status.png",
      "capture": "running product",
      "id": "WEB-19",
      "journey_ids": [
        "UI-06"
      ],
      "name": "Command status in the bar",
      "source_paths": [
        "rust/tonk-core/assets/library/profile.yaml",
        "rust/tonk-fab/src/markup.rs",
        "rust/tonk-worker/src/router/command.rs"
      ],
      "status": "captured",
      "summary": "A command run from the command palette reports in the bar where it got to; a refused one says why instead of vanishing.",
      "surface": "browser"
    },
    {
      "area": "Spaces",
      "artifact": "app/screens/web-20-update-needed.png",
      "capture": "running product",
      "id": "WEB-20",
      "journey_ids": [
        "UI-07"
      ],
      "name": "A space that needs the update",
      "source_paths": [
        "rust/tonk-ui/src/update_notice.rs",
        "rust/tonk-ui/styles.css",
        "rust/tonk-worker/src/router/sync.rs"
      ],
      "status": "captured",
      "summary": "A newer version of Tonk moved this space. It can still be read and edited here, and a strip under the page asks for the update.",
      "surface": "browser"
    },
    {
      "area": "Discovery",
      "artifact": "app/screens/cli-01-help.png",
      "capture": "captured CLI output",
      "id": "CLI-01",
      "journey_ids": [
        "CLI-01",
        "CLI-02"
      ],
      "name": "Command index and help",
      "source_paths": [
        "rust/tonk-cli/src/bin/tonk.rs",
        "rust/tonk-cli/src/guide.rs",
        "rust/tonk-cli/src/output.rs"
      ],
      "status": "captured",
      "summary": "The command index, command help, and embedded guides expose the CLI's user-facing surface before any state changes.",
      "surface": "cli"
    },
    {
      "area": "Spaces",
      "artifact": "app/screens/cli-02-space-inventory.png",
      "capture": "captured CLI output",
      "id": "CLI-02",
      "journey_ids": [
        "SPACE-01",
        "SPACE-02"
      ],
      "name": "Space inventory and selection",
      "source_paths": [
        "rust/tonk-cli/src/space.rs",
        "rust/tonk-cli/src/context.rs",
        "rust/tonk-cli/src/output.rs"
      ],
      "status": "captured",
      "summary": "Human and JSON listings identify local, owned, joined, and unresolved spaces while context rules select one for later commands.",
      "surface": "cli"
    },
    {
      "area": "Spaces",
      "artifact": "app/screens/cli-03-space-lifecycle.png",
      "capture": "captured CLI output",
      "id": "CLI-03",
      "journey_ids": [
        "SPACE-03",
        "SPACE-04",
        "SPACE-05",
        "SPACE-06",
        "SPACE-07",
        "SPACE-08",
        "SPACE-09"
      ],
      "name": "Space lifecycle",
      "source_paths": [
        "rust/tonk-cli/src/space.rs",
        "rust/tonk-cli/src/authoring.rs",
        "rust/tonk-cli/src/output.rs"
      ],
      "status": "captured",
      "summary": "Creation, adoption, binding, removal, and home selection report what changed locally and what data remains.",
      "surface": "cli"
    },
    {
      "area": "Accounts",
      "artifact": "app/screens/cli-04-account-status.png",
      "capture": "captured CLI output",
      "id": "CLI-04",
      "journey_ids": [
        "ACCT-C01",
        "ACCT-C07",
        "ACCT-C08",
        "ACCT-C09",
        "ACCT-C10",
        "ACCT-C11",
        "ACCT-C12",
        "SPACE-10",
        "SPACE-11",
        "SPACE-12"
      ],
      "name": "Account status and devices",
      "source_paths": [
        "rust/tonk-cli/src/bin/tonk.rs",
        "rust/tonk-cli/src/account.rs",
        "rust/tonk-cli/src/account_state.rs",
        "rust/tonk-cli/src/account_session.rs",
        "rust/tonk-cli/src/space_link.rs"
      ],
      "status": "captured",
      "summary": "Account commands report profile, attachment, customer, repository, and device authority without collapsing them into signed-in or signed-out.",
      "surface": "cli"
    },
    {
      "area": "Accounts",
      "artifact": "app/screens/cli-05-account-login.png",
      "capture": "captured CLI output",
      "id": "CLI-05",
      "journey_ids": [
        "ACCT-C02",
        "ACCT-C03",
        "ACCT-C04",
        "ACCT-C05",
        "ACCT-C06",
        "ACCT-C13"
      ],
      "name": "Browser login handoff",
      "source_paths": [
        "rust/tonk-cli/src/account.rs",
        "rust/tonk-cli/src/account_session.rs",
        "rust/tonk-cli/src/callback.rs",
        "rust/tonk-cli/src/handoff.rs"
      ],
      "status": "captured",
      "summary": "CLI login names the browser route, waiting state, cancellation boundary, and activation or recovery result.",
      "surface": "cli"
    },
    {
      "area": "Sync",
      "artifact": "app/screens/cli-06-sync.png",
      "capture": "captured CLI output",
      "id": "CLI-06",
      "journey_ids": [
        "SYNC-01",
        "SYNC-02",
        "SYNC-03",
        "SYNC-04"
      ],
      "name": "Status, pull, push, and auto-sync",
      "source_paths": [
        "rust/tonk-cli/src/sync.rs",
        "rust/tonk-cli/src/auto_sync.rs",
        "rust/tonk-cli/src/output.rs"
      ],
      "status": "captured",
      "summary": "Sync output distinguishes no upstream, synced, ahead, behind, diverged, unavailable, and unauthorized states.",
      "surface": "cli"
    },
    {
      "area": "Collaboration",
      "artifact": "app/screens/cli-07-collaboration.png",
      "capture": "captured CLI output",
      "id": "CLI-07",
      "journey_ids": [
        "ACCT-C13",
        "COLLAB-01",
        "COLLAB-02",
        "COLLAB-03",
        "COLLAB-04",
        "COLLAB-05"
      ],
      "name": "Invite, join, and revoke",
      "source_paths": [
        "rust/tonk-cli/src/handoff.rs",
        "rust/tonk-cli/src/invite.rs",
        "rust/tonk-cli/src/space_link.rs",
        "rust/tonk-cli/src/output.rs"
      ],
      "status": "captured",
      "summary": "Collaboration commands expose the authority being shared, the claimed space, remote choice, and later revocation result.",
      "surface": "cli"
    },
    {
      "area": "Authoring",
      "artifact": "app/screens/cli-08-authoring.png",
      "capture": "captured CLI output",
      "id": "CLI-08",
      "journey_ids": [
        "DATA-01",
        "DATA-02",
        "DATA-03",
        "DATA-04",
        "DATA-05",
        "DATA-06",
        "DATA-08",
        "DATA-09",
        "DATA-12",
        "DATA-13"
      ],
      "name": "Concepts, views, and data verbs",
      "source_paths": [
        "rust/tonk-cli/src/authoring.rs",
        "rust/tonk-cli/src/bin/tonk.rs",
        "rust/tonk-cli/src/data.rs",
        "rust/tonk-cli/src/data_ops.rs",
        "rust/tonk-cli/src/elements.rs",
        "rust/tonk-cli/src/render.rs",
        "rust/tonk-cli/src/log.rs",
        "rust/tonk-cli/src/restore.rs",
        "rust/tonk-cli/src/branches.rs",
        "rust/tonk-display/src/registry.rs",
        "rust/tonk-render/src/page/orchestrate.rs"
      ],
      "status": "captured",
      "summary": "Schema-derived commands expose stable view anchors and entities, then render every matching presentation in browser-equivalent order and frame mode. History inspection and local historical checkout share this CLI surface; the existing capture predates those commands.",
      "surface": "cli"
    },
    {
      "area": "Evaluation",
      "artifact": "app/screens/cli-09-eval.png",
      "capture": "captured CLI output",
      "id": "CLI-09",
      "journey_ids": [
        "DATA-07"
      ],
      "name": "Notation evaluation",
      "source_paths": [
        "rust/tonk-cli/src/eval.rs",
        "rust/tonk-cli/src/output.rs"
      ],
      "status": "captured",
      "summary": "Evaluation reports parse, analysis, match, commit, and sync outcomes for inline, file, and piped input.",
      "surface": "cli"
    },
    {
      "area": "Content",
      "artifact": "app/screens/cli-10-content-transfer.png",
      "capture": "captured CLI output",
      "id": "CLI-10",
      "journey_ids": [
        "DATA-10",
        "DATA-11"
      ],
      "name": "Blob and CSV transfer",
      "source_paths": [
        "rust/tonk-cli/src/blob.rs",
        "rust/tonk-cli/src/transfer.rs",
        "rust/tonk-cli/src/output.rs"
      ],
      "status": "captured",
      "summary": "Blob and transfer commands make content type, content address, input source, output destination, and partial failure explicit.",
      "surface": "cli"
    },
    {
      "area": "Maintenance",
      "artifact": "app/screens/cli-11-maintenance.png",
      "capture": "captured CLI output",
      "id": "CLI-11",
      "journey_ids": [
        "CLI-03",
        "CLI-04",
        "CLI-05",
        "CLI-06",
        "CLI-07",
        "CLI-08"
      ],
      "name": "Remote, identity, migration, telemetry, and update",
      "source_paths": [
        "rust/tonk-cli/src/remote.rs",
        "rust/tonk-cli/src/identity.rs",
        "rust/tonk-cli/src/migrate.rs",
        "rust/tonk-cli/src/telemetry.rs",
        "rust/tonk-cli/src/update.rs"
      ],
      "status": "captured",
      "summary": "Maintenance commands state their local and remote scope, confirmation boundary, privacy behavior, and recovery result.",
      "surface": "cli"
    }
  ],
  "verification": [
    {
      "claim": "Legacy account routes canonicalize without losing intent (Resolve).",
      "device": "fresh-browser",
      "file": "verification/accounts.md",
      "id": "LIFE-01",
      "priority": "P2",
      "result": "—"
    },
    {
      "claim": "Fresh Create yields one root/account/device and a pending customer (Settle).",
      "device": "fresh-browser",
      "file": "verification/accounts.md",
      "id": "LIFE-02",
      "priority": "P1",
      "result": "—"
    },
    {
      "claim": "Existing-email rejection has the decided credential policy and safe retry (Edge cases, suspected B-02).",
      "device": "fresh-browser",
      "file": "verification/accounts.md",
      "id": "LIFE-03",
      "priority": "P1",
      "result": "—"
    },
    {
      "claim": "Cancelling WebAuthn before a credential exists leaves account state unchanged (Cancel and interrupt).",
      "device": "fresh-browser",
      "file": "verification/accounts.md",
      "id": "LIFE-04",
      "priority": "P1",
      "result": "—"
    },
    {
      "claim": "Lost account-create response reconciles instead of creating a second account (Failure checkpoints).",
      "device": "fault + restart",
      "file": "verification/accounts.md",
      "id": "LIFE-05",
      "priority": "P1",
      "result": "—"
    },
    {
      "claim": "Remote create followed by local attachment failure is recoverable through login (Cross a boundary).",
      "device": "fault + restart",
      "file": "verification/accounts.md",
      "id": "LIFE-06",
      "priority": "P1",
      "result": "—"
    },
    {
      "claim": "Busy account actions cannot be abandoned into an unlabelled partial state (Cancel and interrupt, suspected B-04).",
      "device": "fault",
      "file": "verification/accounts.md",
      "id": "LIFE-07",
      "priority": "P1",
      "result": "—"
    },
    {
      "claim": "Every browser-create checkpoint has a deterministic restart outcome (Browser create checkpoints).",
      "device": "restart",
      "file": "verification/accounts.md",
      "id": "LIFE-08",
      "priority": "P1",
      "result": "—"
    },
    {
      "claim": "Missing and damaged activation links do no network/account work (Exit early).",
      "device": "fresh-browser",
      "file": "verification/accounts.md",
      "id": "LIFE-09",
      "priority": "P1",
      "result": "—"
    },
    {
      "claim": "Activation maps success, expired, service error, malformed body, and offline distinctly (Browser response contract).",
      "device": "fault",
      "file": "verification/accounts.md",
      "id": "LIFE-10",
      "priority": "P1",
      "result": "—"
    },
    {
      "claim": "Activation is single-submit and idempotent (Edge cases, suspected B-05).",
      "device": "two-actor",
      "file": "verification/accounts.md",
      "id": "LIFE-11",
      "priority": "P1",
      "result": "—"
    },
    {
      "claim": "Activation confirmed in another browser reaches the waiting one without a reload (Remain in flight).",
      "device": "two-actor + second-browser",
      "file": "verification/accounts.md",
      "id": "LIFE-24",
      "priority": "P1",
      "result": "—"
    },
    {
      "claim": "The settings panel reflects an account the registration cluster created, in place (Settle).",
      "device": "returning-browser",
      "file": "verification/accounts.md",
      "id": "LIFE-25",
      "priority": "P1",
      "result": "—"
    },
    {
      "claim": "The cluster answers about an address it has already been told about (Resolve).",
      "device": "returning-browser",
      "file": "verification/accounts.md",
      "id": "LIFE-26",
      "priority": "P1",
      "result": "—"
    },
    {
      "claim": "The accountless browser reopens one onboarding identity (Simple case).",
      "device": "fresh-browser + restart + Safari/Chrome/Firefox",
      "file": "verification/accounts.md",
      "id": "LIFE-27",
      "priority": "P1",
      "result": "—"
    },
    {
      "claim": "A customer waiting for email confirmation remains an account on every surface (Remain in flight).",
      "device": "returning-browser + responsive",
      "file": "verification/accounts.md",
      "id": "LIFE-28",
      "priority": "P1",
      "result": "—"
    },
    {
      "claim": "Every browser account failure names the failed action, safe remaining state, and next step (Output, errors, and recovery).",
      "device": "fault + keyboard",
      "file": "verification/accounts.md",
      "id": "LIFE-29",
      "priority": "P1",
      "result": "—"
    },
    {
      "claim": "Registered customer sees pending notice and resend recovery (Remain in flight).",
      "device": "returning-browser",
      "file": "verification/accounts.md",
      "id": "LIFE-12",
      "priority": "P2",
      "result": "—"
    },
    {
      "claim": "Local-only space remains usable before activation and attaches afterward (Simple case).",
      "device": "offline + returning-browser",
      "file": "verification/accounts.md",
      "id": "LIFE-13",
      "priority": "P1",
      "result": "—"
    },
    {
      "claim": "Fresh-browser login links one device and survives restart (Settle).",
      "device": "second-browser",
      "file": "verification/accounts.md",
      "id": "LIFE-14",
      "priority": "P1",
      "result": "—"
    },
    {
      "claim": "Logout then same-account login reuses the device safely (Simple case).",
      "device": "returning-browser",
      "file": "verification/accounts.md",
      "id": "LIFE-15",
      "priority": "P1",
      "result": "Automated: it_signs_back_into_the_same_account_after_signing_out."
    },
    {
      "claim": "Browser and CLI logout are local-first when provider detach fails (Settle).",
      "device": "offline + restart",
      "file": "verification/accounts.md",
      "id": "LIFE-16",
      "priority": "P1",
      "result": "—"
    },
    {
      "claim": "Sign-out and different-account login select existing profiles without rebinding retained local work (Resolve).",
      "device": "returning-browser + two-actor",
      "file": "verification/accounts.md",
      "id": "LIFE-17",
      "priority": "P1",
      "result": "Automated: it_adds_a_second_account_and_switches_between_disjoint_space_lists and it_signs_into_another_account_without_rebinding_retained_local_spaces."
    },
    {
      "claim": "Two browser accounts switch without leaking spaces or in-flight results (Settle).",
      "device": "two-actor",
      "file": "verification/accounts.md",
      "id": "LIFE-18",
      "priority": "P1",
      "result": "Automated in it_signs_into_another_account_without_rebinding_retained_local_spaces plus the worker stale-client regression."
    },
    {
      "claim": "Unconfigured and unhydrated account states are visible and recoverable (Resolve).",
      "device": "fault + returning-browser",
      "file": "verification/accounts.md",
      "id": "LIFE-19",
      "priority": "P1",
      "result": "—"
    },
    {
      "claim": "Suspended/unreachable customer does not hide local account or space state (Interactions).",
      "device": "offline + two-actor",
      "file": "verification/accounts.md",
      "id": "LIFE-20",
      "priority": "P1",
      "result": "—"
    },
    {
      "claim": "Enter/blur/concurrent account renames have one defined result (Edge cases).",
      "device": "two-actor + fault",
      "file": "verification/accounts.md",
      "id": "LIFE-21",
      "priority": "P1",
      "result": "—"
    },
    {
      "claim": "CLI status reports every local state without remote dependency (Resolve).",
      "device": "cli + corrupt",
      "file": "verification/accounts.md",
      "id": "LIFE-22",
      "priority": "P1",
      "result": "—"
    },
    {
      "claim": "Settings geometry preserves one coherent Account/Devices surface (Settings presentation decision).",
      "device": "browser + keyboard + responsive",
      "file": "verification/accounts.md",
      "id": "LIFE-23",
      "priority": "P2",
      "result": "—"
    },
    {
      "claim": "Re-sign-in selects the current device grant (The simple case).",
      "device": "returning-browser + restart",
      "file": "verification/accounts.md",
      "id": "LIFE-30",
      "priority": "P1",
      "result": "Focused regressions: it_replaces_obsolete_device_grants_and_repairs_a_repeat, it_repairs_obsolete_grants_when_following_an_existing_root, it_retracts_a_device_grant_added_after_the_branch_was_cached. it_keeps_the_current_device_grant_after_account_hydration also passes against a real local access service: old grant revoked, fresh grant installed, first-hydration and already-hydrated cases, bidirectional remote edits without restart. Live passkey and native callback with this patch remain unverified."
    },
    {
      "claim": "A first sign-in on a browser new to the account says the spaces are arriving, and never draws a half-synced page (Remain in flight, BUG-351).",
      "device": "fresh-browser + slow link",
      "file": "verification/accounts.md",
      "id": "LIFE-31",
      "priority": "P1",
      "result": "Browser: it_shows_the_account_arriving_after_a_first_sign_in passes against the dev build and fails without the worker fix with the reported No \\ui\\ view for tonk:site dump. Worker: a_first_contact_never_sends_profile_main_without_its_library, a_profile_stream_waits_out_a_hydration, the_last_navigation_during_a_hydration_wins. CI unverified at the time of writing."
    },
    {
      "claim": "Account dialogs wear settings' palette and sheet in light and dark (Settings presentation decision).",
      "device": "fresh-browser + both schemes",
      "file": "verification/accounts.md",
      "id": "LIFE-32",
      "priority": "P2",
      "result": "Browser: it_draws_the_sign_in_page_in_the_schemes_the_hub_does (ground, ink and inline-link ink in both schemes); it_sets_up_a_recovery_phrase_and_signs_in_with_it_in_a_fresh_browser (the phrase card is a centred task sheet). Static: style-boundaries.test.mjs. Dialogs captured in both schemes on the dev build."
    },
    {
      "claim": "Linked browser approves a waiting CLI end to end (Simple case).",
      "device": "hybrid",
      "file": "verification/accounts.md",
      "id": "HANDOFF-01",
      "priority": "P1",
      "result": "—"
    },
    {
      "claim": "Unlinked browser creates/logs in before approving without losing callback (Resolve).",
      "device": "hybrid + fresh-browser",
      "file": "verification/accounts.md",
      "id": "HANDOFF-02",
      "priority": "P1",
      "result": "—"
    },
    {
      "claim": "Browser decline reaches CLI promptly and commits no CLI authority (Exit early).",
      "device": "hybrid",
      "file": "verification/accounts.md",
      "id": "HANDOFF-03",
      "priority": "P1",
      "result": "—"
    },
    {
      "claim": "Ctrl-C during callback wait exits code 4 and stays signed out (Exit early).",
      "device": "cli",
      "file": "verification/accounts.md",
      "id": "HANDOFF-04",
      "priority": "P1",
      "result": "—"
    },
    {
      "claim": "SIGTERM/forced exit before approval leaves no resumable or remote state (Cancel and interrupt).",
      "device": "restart",
      "file": "verification/accounts.md",
      "id": "HANDOFF-05",
      "priority": "P1",
      "result": "—"
    },
    {
      "claim": "Missing/malformed callback query cannot authorize (Resolve).",
      "device": "fresh-browser",
      "file": "verification/accounts.md",
      "id": "HANDOFF-06",
      "priority": "P1",
      "result": "—"
    },
    {
      "claim": "Invalid callback payload installs no authority (Cross a boundary).",
      "device": "hybrid + fault",
      "file": "verification/accounts.md",
      "id": "HANDOFF-07",
      "priority": "P1",
      "result": "—"
    },
    {
      "claim": "Crash after browser registration but before callback receipt reconciles one generation (Edge cases, suspected B-01).",
      "device": "hybrid + restart",
      "file": "verification/accounts.md",
      "id": "HANDOFF-08",
      "priority": "P1",
      "result": "—"
    },
    {
      "claim": "Every post-callback native write has a safe fresh-process recovery (Open questions).",
      "device": "hybrid + restart",
      "file": "verification/accounts.md",
      "id": "HANDOFF-09",
      "priority": "P1",
      "result": "—"
    },
    {
      "claim": "Account store failure is detected before approval where possible (Cancel and interrupt).",
      "device": "cli + locked/corrupt",
      "file": "verification/accounts.md",
      "id": "HANDOFF-10",
      "priority": "P1",
      "result": "—"
    },
    {
      "claim": "Hydration timeout settles logged in but unhydrated, then sync recovers (Settle).",
      "device": "hybrid + offline",
      "file": "verification/accounts.md",
      "id": "HANDOFF-11",
      "priority": "P1",
      "result": "—"
    },
    {
      "claim": "Page-supplied deployment provider overrides CLI default safely (Edge cases).",
      "device": "hybrid",
      "file": "verification/accounts.md",
      "id": "HANDOFF-12",
      "priority": "P2",
      "result": "—"
    },
    {
      "claim": "Concurrent login/logout cannot create two active sessions or deadlock (Interactions).",
      "device": "cli + two-actor",
      "file": "verification/accounts.md",
      "id": "HANDOFF-13",
      "priority": "P1",
      "result": "—"
    },
    {
      "claim": "Browser profile switch cannot authorize CLI from the wrong account (Cancel and interrupt).",
      "device": "hybrid + two-actor",
      "file": "verification/accounts.md",
      "id": "HANDOFF-14",
      "priority": "P1",
      "result": "—"
    },
    {
      "claim": "Broken CLI stdout after URL/result does not replay authorization (Interactions).",
      "device": "hybrid + pipe",
      "file": "verification/accounts.md",
      "id": "HANDOFF-15",
      "priority": "P2",
      "result": "—"
    },
    {
      "claim": "HTTPS approval reaches loopback without relying on a cross-scheme POST body (Remain in flight).",
      "device": "hybrid + Safari/Chrome/Firefox",
      "file": "verification/accounts.md",
      "id": "HANDOFF-16",
      "priority": "P1",
      "result": "—"
    },
    {
      "claim": "CLI login reconciles pre-account spaces without changing their identity or hiding deferred invite rotation (Settle).",
      "device": "hybrid + restart",
      "file": "verification/accounts.md",
      "id": "HANDOFF-17",
      "priority": "P1",
      "result": "—"
    },
    {
      "claim": "Missing or unsafe return redirects use a legible local fallback without changing the terminal outcome (Settle).",
      "device": "hybrid + responsive",
      "file": "verification/accounts.md",
      "id": "HANDOFF-18",
      "priority": "P2",
      "result": "—"
    },
    {
      "claim": "Empty-space prompt connects an agent CLI to the exact originating space (Agent handoff).",
      "device": "historical / retired + second-client",
      "file": "verification/accounts.md",
      "id": "HANDOFF-19",
      "priority": "P1",
      "result": "Automated lower-layer and browser-authorization coverage; published-package round trip and live browser receipt remain unrun."
    },
    {
      "claim": "Agent connection validates before authority and retains a named recovery path after interruption (Interrupted agent connection).",
      "device": "historical / retired",
      "file": "verification/accounts.md",
      "id": "HANDOFF-20",
      "priority": "P1",
      "result": "Automated preflight/approval/fallback/exact-invitation/spoof-rejection/receipt coverage; revoked-authority reclaim, command interruption, remote-offline recovery, and whole-process original-invite retry remain unrun."
    },
    {
      "claim": "Explicit tool connection imports without a CLI account while person links remain browser-only membership (Scoped tool connection).",
      "device": "hybrid + restart + two-actor",
      "file": "verification/accounts.md",
      "id": "HANDOFF-21",
      "priority": "P1",
      "result": "Native routing/account/isolation and worker/FAB checks passed during Plan 005. The feature-enabled packaged archive ran and passed tool_connection_rejects_person_links_and_confirms_the_cli and it_keeps_copied_agent_grants_independent_of_cli_accounts; the existing person-membership browser journey also passed. Plan 007 adds passing confirmed-only/named settings, legacy/inactive-row filtering/retry and account-grid browser tests, including settings 390px, keyboard and reduced-motion checks. See the scoped-tool journey for artifact and source boundaries. Status remains Drafted pending connect-dialog/profile-switch, Safari, deployed and global-enforcement evidence."
    },
    {
      "claim": "Device list identifies self separately from shared rows (Resolve).",
      "device": "returning-browser",
      "file": "verification/accounts.md",
      "id": "AUTH-01",
      "priority": "P2",
      "result": "—"
    },
    {
      "claim": "Revoke deep link selects but does not authorize (Resolve).",
      "device": "returning-browser",
      "file": "verification/accounts.md",
      "id": "AUTH-02",
      "priority": "P1",
      "result": "—"
    },
    {
      "claim": "Revoking another device denies later remote access and preserves unrelated/local state (Settle).",
      "device": "two-actor + fault",
      "file": "verification/accounts.md",
      "id": "AUTH-03",
      "priority": "P1",
      "result": "—"
    },
    {
      "claim": "Self-revocation disables authority and leaves an escape path (Settle).",
      "device": "two-actor",
      "file": "verification/accounts.md",
      "id": "AUTH-04",
      "priority": "P1",
      "result": "—"
    },
    {
      "claim": "Partial revocation publication is visible and retryable (Remain in flight).",
      "device": "fault + two-actor",
      "file": "verification/accounts.md",
      "id": "AUTH-05",
      "priority": "P1",
      "result": "—"
    },
    {
      "claim": "Exact hosted-space deletion removes only the reviewed owned subject (Settle).",
      "device": "returning-browser",
      "file": "verification/accounts.md",
      "id": "AUTH-06",
      "priority": "P1",
      "result": "—"
    },
    {
      "claim": "Joined/missing/stale exact-space plans cannot widen deletion scope (Resolve).",
      "device": "two-actor",
      "file": "verification/accounts.md",
      "id": "AUTH-07",
      "priority": "P1",
      "result": "—"
    },
    {
      "claim": "Whole-account deletion releases exact owned scope and rotates deleted profile (Settle).",
      "device": "returning-browser + fault",
      "file": "verification/accounts.md",
      "id": "AUTH-08",
      "priority": "P1",
      "result": "—"
    },
    {
      "claim": "Wrong confirmation phrase, Cancel, and passkey rejection delete nothing (Exit early).",
      "device": "fresh-browser",
      "file": "verification/accounts.md",
      "id": "AUTH-09",
      "priority": "P1",
      "result": "—"
    },
    {
      "claim": "Lost/partial deletion response reconciles exact per-subject results (Remain in flight).",
      "device": "fault + restart",
      "file": "verification/accounts.md",
      "id": "AUTH-10",
      "priority": "P1",
      "result": "—"
    },
    {
      "claim": "Deleted/revoked stale devices cannot recreate account or hosted space (Edge cases).",
      "device": "two-actor",
      "file": "verification/accounts.md",
      "id": "AUTH-11",
      "priority": "P1",
      "result": "—"
    },
    {
      "claim": "Adding a passkey does not leave an unexplained orphan on fact/publish failure (Cross a boundary).",
      "device": "fault + restart",
      "file": "verification/accounts.md",
      "id": "AUTH-12",
      "priority": "P1",
      "result": "—"
    },
    {
      "claim": "Every command/subcommand is reachable through help and mapped to a journey (Inventory).",
      "device": "TTY + pipe",
      "file": "verification/cli-spaces-ui.md",
      "id": "CLI-01",
      "priority": "P2",
      "result": "—"
    },
    {
      "claim": "Help and usage errors create no profile/site/lock/telemetry mutation (Exit early).",
      "device": "cli",
      "file": "verification/cli-spaces-ui.md",
      "id": "CLI-02",
      "priority": "P1",
      "result": "—"
    },
    {
      "claim": "Space selection precedence is flag, environment, nearest binding, then none (Resolve).",
      "device": "cli",
      "file": "verification/cli-spaces-ui.md",
      "id": "CLI-03",
      "priority": "P1",
      "result": "—"
    },
    {
      "claim": "Human/JSON/notation/CSV/HTML/blob stdout stays free of diagnostics (Interactions).",
      "device": "pipe",
      "file": "verification/cli-spaces-ui.md",
      "id": "CLI-04",
      "priority": "P2",
      "result": "—"
    },
    {
      "claim": "--verbose expands the chain without changing product result (Resolve).",
      "device": "cli",
      "file": "verification/cli-spaces-ui.md",
      "id": "CLI-05",
      "priority": "P2",
      "result": "—"
    },
    {
      "claim": "Dry-run never commits or touches remote (Exit early).",
      "device": "cli + offline",
      "file": "verification/cli-spaces-ui.md",
      "id": "CLI-06",
      "priority": "P1",
      "result": "—"
    },
    {
      "claim": "Local commit followed by push failure reports committed-local and retries safely (Settle).",
      "device": "cli + fault",
      "file": "verification/cli-spaces-ui.md",
      "id": "CLI-07",
      "priority": "P1",
      "result": "—"
    },
    {
      "claim": "Lost remote response is reconciled before mutation replay (Recovery rules).",
      "device": "cli + fault",
      "file": "verification/cli-spaces-ui.md",
      "id": "CLI-08",
      "priority": "P1",
      "result": "—"
    },
    {
      "claim": "Broken stdout after commit cannot cause mutation replay (Edge cases).",
      "device": "pipe + restart",
      "file": "verification/cli-spaces-ui.md",
      "id": "CLI-09",
      "priority": "P1",
      "result": "—"
    },
    {
      "claim": "SIGINT/SIGTERM at each command-family boundary has explicit state (Cancel and interrupt).",
      "device": "restart",
      "file": "verification/cli-spaces-ui.md",
      "id": "CLI-10",
      "priority": "P1",
      "result": "—"
    },
    {
      "claim": "Locked, read-only/full, malformed, and unsupported local state fail safely (Error families).",
      "device": "cli + locked/corrupt",
      "file": "verification/cli-spaces-ui.md",
      "id": "CLI-11",
      "priority": "P2",
      "result": "—"
    },
    {
      "claim": "CI discovers every intended CLI test, including native-only exceptions (Open questions).",
      "device": "ci",
      "file": "verification/cli-spaces-ui.md",
      "id": "CLI-12",
      "priority": "P1",
      "result": "—"
    },
    {
      "claim": "Space list distinguishes empty, registered, data-only, missing-data, and account-listed state (Resolve).",
      "device": "cli",
      "file": "verification/cli-spaces-ui.md",
      "id": "SPACE-01",
      "priority": "P2",
      "result": "—"
    },
    {
      "claim": "Local-only creation is atomic or recoverable at site/registry/binding checkpoints (Cross a boundary).",
      "device": "restart",
      "file": "verification/cli-spaces-ui.md",
      "id": "SPACE-02",
      "priority": "P1",
      "result": "—"
    },
    {
      "claim": "Signed-in creation retains ownership locally while service is pending/unavailable (Remain in flight).",
      "device": "offline + restart",
      "file": "verification/cli-spaces-ui.md",
      "id": "SPACE-03",
      "priority": "P1",
      "result": "—"
    },
    {
      "claim": "space new --site adopts only a valid existing site and never overwrites (Resolve).",
      "device": "cli + locked/corrupt",
      "file": "verification/cli-spaces-ui.md",
      "id": "SPACE-04",
      "priority": "P1",
      "result": "—"
    },
    {
      "claim": "Use/unbind changes only exact selection pointers (Settle).",
      "device": "cli",
      "file": "verification/cli-spaces-ui.md",
      "id": "SPACE-05",
      "priority": "P2",
      "result": "—"
    },
    {
      "claim": "Local remove decline changes nothing; confirmed remove has recoverable checkpoints (Cross a boundary).",
      "device": "TTY + restart",
      "file": "verification/cli-spaces-ui.md",
      "id": "SPACE-06",
      "priority": "P1",
      "result": "—"
    },
    {
      "claim": "--keep-data unregisters without deleting and later adoption restores it (Settle).",
      "device": "cli + restart",
      "file": "verification/cli-spaces-ui.md",
      "id": "SPACE-07",
      "priority": "P1",
      "result": "—"
    },
    {
      "claim": "Signed-in creation and later linking are generation/subject-idempotent (Cross a boundary).",
      "device": "fault + restart",
      "file": "verification/cli-spaces-ui.md",
      "id": "SPACE-08",
      "priority": "P1",
      "result": "—"
    },
    {
      "claim": "Link refuses signed-out, joined, foreign-owned, and mismatched-upstream targets safely while treating the same-account owner as resumable (Exit early).",
      "device": "cli",
      "file": "verification/cli-spaces-ui.md",
      "id": "SPACE-09",
      "priority": "P1",
      "result": "—"
    },
    {
      "claim": "Account directory list/pull and the FABB switcher handle duplicates, offline cache, missing/stale and exact subjects (Space-switcher and absent-space presentation decision).",
      "device": "cli + browser + offline",
      "file": "verification/cli-spaces-ui.md",
      "id": "SPACE-10",
      "priority": "P1",
      "result": "—"
    },
    {
      "claim": "Account-space pull crash cannot leave invisible or duplicate replica (Edge cases).",
      "device": "restart",
      "file": "verification/cli-spaces-ui.md",
      "id": "SPACE-11",
      "priority": "P1",
      "result": "—"
    },
    {
      "claim": "Hub confirmation removes its exact local space while cancellation remains an exit-early path (Settle).",
      "device": "fresh-browser + keyboard",
      "file": "verification/cli-spaces-ui.md",
      "id": "SPACE-12",
      "priority": "P1",
      "result": "Pass (local, 2026-08-29): the focused real-browser regression completed every step against the built product."
    },
    {
      "claim": "Concurrent registry writers serialize the complete logical mutation (Interactions with other systems).",
      "device": "two-process + locked",
      "file": "verification/cli-spaces-ui.md",
      "id": "SPACE-13",
      "priority": "P1",
      "result": "Pass (native, 2026-08-30): focused real-binary create/create and bind/remove overlap regressions."
    },
    {
      "claim": "Hub duplication creates an independent identity (Duplicate a space).",
      "device": "fresh-browser + native",
      "file": "verification/cli-spaces-ui.md",
      "id": "SPACE-14",
      "priority": "P1",
      "result": "Partial pass (2026-09-29, post-rebase artifact 12b87892fca818d5): browser menu/name/create/navigation and native data/identity/containment checks pass. Interrupted writes, remote hydration and retry after response loss are unrun."
    },
    {
      "claim": "Visited homes have blurred cached Hub previews without background space mounts (Space directory).",
      "device": "browser + cache failure",
      "file": "verification/cli-spaces-ui.md",
      "id": "SPACE-16",
      "priority": "P2",
      "result": "Partial pass: focused Node contracts and pre-rebase Chrome desktop/narrow smoke check. Discover-integrated browser, other browsers and physical-device performance unrun."
    },
    {
      "claim": "Status reports R0–R6 without mutation (Settle).",
      "device": "two-actor",
      "file": "verification/cli-spaces-ui.md",
      "id": "SYNC-01",
      "priority": "P1",
      "result": "—"
    },
    {
      "claim": "Push handles concurrent head and lost response without lost update/duplicate commit (Remain in flight).",
      "device": "two-actor + fault",
      "file": "verification/cli-spaces-ui.md",
      "id": "SYNC-02",
      "priority": "P1",
      "result": "—"
    },
    {
      "claim": "Pull does not destructively resolve ahead/diverged and recovers before ref update (Cancel and interrupt).",
      "device": "two-actor + restart",
      "file": "verification/cli-spaces-ui.md",
      "id": "SYNC-03",
      "priority": "P1",
      "result": "—"
    },
    {
      "claim": "Sharing a space with no account raises registration in place and finishes the interrupted share (Cross a boundary).",
      "device": "fresh-browser",
      "file": "verification/cli-spaces-ui.md",
      "id": "COLLAB-00",
      "priority": "P1",
      "result": "—"
    },
    {
      "claim": "Invite remote/base/shortening variants produce the intended URL without leaking authority (Resolve).",
      "device": "cli + offline",
      "file": "verification/cli-spaces-ui.md",
      "id": "COLLAB-01",
      "priority": "P2",
      "result": "—"
    },
    {
      "claim": "Join/claim is atomic across claim, site, registry, binding, remote setup (Cross a boundary).",
      "device": "fault + restart",
      "file": "verification/cli-spaces-ui.md",
      "id": "COLLAB-02",
      "priority": "P1",
      "result": "—"
    },
    {
      "claim": "Accountless claim survives later account link and second-device recovery (Edge cases).",
      "device": "hybrid + second-browser",
      "file": "verification/cli-spaces-ui.md",
      "id": "COLLAB-03",
      "priority": "P1",
      "result": "—"
    },
    {
      "claim": "Revocation denies later remote work without falsifying retained local state (Settle).",
      "device": "two-actor + offline",
      "file": "verification/cli-spaces-ui.md",
      "id": "COLLAB-04",
      "priority": "P1",
      "result": "—"
    },
    {
      "claim": "Share, members, and recovery stay attached to the v0.17 FABB (Share-menu presentation decision).",
      "device": "browser + touch",
      "file": "verification/cli-spaces-ui.md",
      "id": "COLLAB-05",
      "priority": "P2",
      "result": "Partial (component, 2026-09-22): FABB Wasm suites cover double-click, refusal routing, contained task ownership, responsive panels, and 12-member reset/update/retract. Real copied-link use, account completion, touch device, and Safari remain unrun."
    },
    {
      "claim": "Only whoever runs a space is offered to publish it, and publishing from the FABB or the palette leaves a public ticket that unpublishing takes back and revokes (Ticket links and public spaces decision).",
      "device": "browser + palette",
      "file": "verification/cli-spaces-ui.md",
      "id": "COLLAB-06",
      "priority": "P1",
      "result": "Partial (local real-browser, 3c83082, 2026-10-09): it_opens_a_published_space_to_a_visitor_as_an_observer publishes from the FABB and unpublishes from the palette. The member/reader not-offered half and a refused publish are unrun."
    },
    {
      "claim": "A visitor with no access opens a published space from its bare address, or from a link into one of its pages, as an observer, without a reload, and meets the private wall once it is unpublished (Ticket links and public spaces decision).",
      "device": "fresh-browser + encoded address",
      "file": "verification/cli-spaces-ui.md",
      "id": "COLLAB-07",
      "priority": "P1",
      "result": "Pass (local real-browser, 2026-10-09, on top of 3c83082 with the in-place reload): the stuck first load reported on the preview reproduced locally before the fix and passes after it. A deployment pass remains unrun from this environment. Deep link (BUG-220, 2026-11-03): a link into a page of the space (/space/did%3Akey%3A…/notebook/…) claimed nothing and left the page silently; the worker test now opens it from a notebook route and refuses it as Private after unpublish. The real-browser pass for a deep link is not yet run."
    },
    {
      "claim": "Concept and all view kinds round-trip through list/show/render (Inventory).",
      "device": "cli",
      "file": "verification/cli-spaces-ui.md",
      "id": "DATA-01",
      "priority": "P2",
      "result": "—"
    },
    {
      "claim": "view add --home and space home are atomically visible as browser home (Open questions).",
      "device": "hybrid",
      "file": "verification/cli-spaces-ui.md",
      "id": "DATA-02",
      "priority": "P1",
      "result": "Partial (component, 2026-09-22): explicit mint and complete prompt render pass; local import and running-product home replacement remain unrun."
    },
    {
      "claim": "Assert/update/no-op/retract preserve untouched fields and handle concurrent claims (Inventory).",
      "device": "cli + two-actor",
      "file": "verification/cli-spaces-ui.md",
      "id": "DATA-03",
      "priority": "P1",
      "result": "—"
    },
    {
      "claim": "Eval input modes and output modes agree (Resolve).",
      "device": "pipe",
      "file": "verification/cli-spaces-ui.md",
      "id": "DATA-04",
      "priority": "P2",
      "result": "—"
    },
    {
      "claim": "Render/blob/export outputs handle missing targets and output failure safely (Inventory).",
      "device": "pipe + fault",
      "file": "verification/cli-spaces-ui.md",
      "id": "DATA-05",
      "priority": "P2",
      "result": "—"
    },
    {
      "claim": "Import is row-safe and retryable after malformed/partial failure (Cross a boundary).",
      "device": "restart",
      "file": "verification/cli-spaces-ui.md",
      "id": "DATA-06",
      "priority": "P1",
      "result": "—"
    },
    {
      "claim": "Space AGENTS claim round-trips default file, named file, and stdin (Inventory).",
      "device": "pipe",
      "file": "verification/cli-spaces-ui.md",
      "id": "DATA-07",
      "priority": "P2",
      "result": "—"
    },
    {
      "claim": "View creation exposes the stable anchor and derived entity before later commands need either identity (Inventory).",
      "device": "cli",
      "file": "verification/cli-spaces-ui.md",
      "id": "DATA-08",
      "priority": "P2",
      "result": "—"
    },
    {
      "claim": "Headless rendering matches the browser's multi-view frame boundary (Inventory).",
      "device": "cli",
      "file": "verification/cli-spaces-ui.md",
      "id": "DATA-09",
      "priority": "P2",
      "result": "—"
    },
    {
      "claim": "Historical checkout preserves the original branch and subsequent commands follow the selection (Inventory).",
      "device": "cli + restart",
      "file": "verification/cli-spaces-ui.md",
      "id": "DATA-13",
      "priority": "P1",
      "result": "Automated coverage: history_checkout_persists_selection_and_keeps_main_intact and restore integration tests. Process termination during create/switch and storage faults remain unverified."
    },
    {
      "claim": "Writers on one replica each land instead of failing one another: every local writer waits for its branch's turn (Interactions with other systems).",
      "device": "two-process",
      "file": "verification/cli-spaces-ui.md",
      "id": "DATA-14",
      "priority": "P1",
      "result": "Automated coverage: concurrent_writers::it_lands_every_concurrent_eval and concurrent_writers::it_lands_a_long_eval_against_back_to_back_short_ones (real binary, separate processes); account_queue::it_waits_for_the_account_branch_while_another_process_writes_it for the account repository's branch; the writers run in-process (TONK_DAEMON=0) and through the profile's daemon (…_through_the_daemon), and concurrent_writers::it_runs_space_commands_through_the_daemon_by_default, …_here_when_the_daemon_is_off, …_leaves_when_idle_unless_leased and …_hands_over_to_a_daemon_of_a_newer_build pin the daemon's path and lifecycle; sync::…::eval_queues_its_push_and_a_later_command_reports_it_failed pins background push. Writers outside the queue remain unverified."
    },
    {
      "claim": "Carry/account migrations are idempotent and crash-recoverable (Inventory).",
      "device": "restart",
      "file": "verification/cli-spaces-ui.md",
      "id": "MAINT-01",
      "priority": "P1",
      "result": "—"
    },
    {
      "claim": "Telemetry precedence and privacy are stable (Interactions).",
      "device": "cli",
      "file": "verification/cli-spaces-ui.md",
      "id": "MAINT-02",
      "priority": "P2",
      "result": "—"
    },
    {
      "claim": "Update download/verify/swap rolls back safely on interruption (Cross a boundary).",
      "device": "restart + fault",
      "file": "verification/cli-spaces-ui.md",
      "id": "MAINT-03",
      "priority": "P1",
      "result": "—"
    },
    {
      "claim": "Every route family mounts exactly one correct top-level element (Resolve).",
      "device": "fresh-browser",
      "file": "verification/cli-spaces-ui.md",
      "id": "UI-01",
      "priority": "P1",
      "result": "First-root/returning-Hub Chrome regression and four worker tests passed locally. Full route matrix, Safari, and crash-at-each-write remain unrun."
    },
    {
      "claim": "First/returning/offline boot has bounded visible recovery (Remain in flight).",
      "device": "fresh-browser + offline",
      "file": "verification/cli-spaces-ui.md",
      "id": "UI-02",
      "priority": "P1",
      "result": "—"
    },
    {
      "claim": "Service-worker update preserves a usable account UI across library generations (Cross a boundary).",
      "device": "two-actor + legacy-account",
      "file": "verification/cli-spaces-ui.md",
      "id": "UI-03",
      "priority": "P1",
      "result": "Exact pre-stack fixture reproduces schema-validation failure on staging d69c737ef. Worker regressions profile_library_upgrades_* check migration, decoded stylesheet bindings, preservation and idempotence. Deployed account recovery, Safari, and the full two-generation UI journey remain unverified."
    },
    {
      "claim": "Account gate permits provider-free/local use and blocks only authority-specific work (Exit early).",
      "device": "returning-browser + offline",
      "file": "verification/cli-spaces-ui.md",
      "id": "UI-04",
      "priority": "P1",
      "result": "—"
    },
    {
      "claim": "Profile switch/revoke/delete invalidates stale DOM authority (Remain in flight).",
      "device": "two-actor",
      "file": "verification/cli-spaces-ui.md",
      "id": "UI-05",
      "priority": "P1",
      "result": "—"
    },
    {
      "claim": "Blank/configured/invalid home and inspector routes settle visibly and interactively (Settle).",
      "device": "returning-browser",
      "file": "verification/cli-spaces-ui.md",
      "id": "UI-06",
      "priority": "P1",
      "result": "—"
    },
    {
      "claim": "Deployment misconfiguration fails closed with diagnostics (Edge cases).",
      "device": "fault",
      "file": "verification/cli-spaces-ui.md",
      "id": "UI-07",
      "priority": "P1",
      "result": "—"
    },
    {
      "claim": "Async custom element disconnect cannot repaint a later route/profile (Cancel and interrupt).",
      "device": "browser",
      "file": "verification/cli-spaces-ui.md",
      "id": "UI-08",
      "priority": "P2",
      "result": "—"
    },
    {
      "claim": "Busy/errors/confirmations are keyboard, touch, and screen-reader usable (Interactions).",
      "device": "keyboard + touch",
      "file": "verification/cli-spaces-ui.md",
      "id": "UI-09",
      "priority": "P2",
      "result": "—"
    },
    {
      "claim": "Compact and zoomed layouts retain the full interaction (Edge cases).",
      "device": "browser",
      "file": "verification/cli-spaces-ui.md",
      "id": "UI-10",
      "priority": "P3",
      "result": "—"
    },
    {
      "claim": "Boot and transient space loading use one accessible, destination-neutral treatment (Loading presentation decision).",
      "device": "browser + reduced-motion + fault",
      "file": "verification/cli-spaces-ui.md",
      "id": "UI-11",
      "priority": "P2",
      "result": "—"
    },
    {
      "claim": "Doctor remains usable during boot failure and produces a reviewable debug bundle (Doctor diagnostics).",
      "device": "browser + fault",
      "file": "verification/cli-spaces-ui.md",
      "id": "UI-12",
      "priority": "P1",
      "result": "Node contracts and isolated Chrome fixtures passed. Full Trunk/installed-worker lifecycle, actual account services, Safari and hosted behavior unrun."
    },
    {
      "claim": "A space moved by a newer version asks for the update and loses nothing (A newer version moved a space).",
      "device": "two-actor + newer format",
      "file": "verification/cli-spaces-ui.md",
      "id": "UI-13",
      "priority": "P1",
      "result": "Manual run on 2026-12-29 at a9f5971e0 in Chrome with a trial build on the newer format: passed. Five runs that saved during the update kept all 1,420 saves. Safari and hosted operation remain unrun."
    }
  ],
  "verificationResults": {
    "blocked": 0,
    "fail": 0,
    "other": 20,
    "pass": 3,
    "unrun": 107
  },
  "visualCommit": "49a873a23"
};
