# tonk-ui

The Trunk-built single-page web application that is the Tonk shell.

This crate bundles the browser-facing Tonk app: a Leptos (CSR) front end, the
service worker that backs every `/api/*` request, and the custom elements the UI
hosts. Trunk compiles it to Wasm and assembles `dist/` from [`index.html`](./index.html),
[`Trunk.toml`](./Trunk.toml), and the static assets under [`assets/`](./assets).
The shell mounts into the page, the service worker (`tonk-worker`) installs, and
an otherwise-uncontrolled first-install page asks it for control. Once the
worker is controlling, the UI's `/api/*` fetches route through it.

## Doctor route

Open `/doctor` (or `/doctor/`) for a browser diagnostic snapshot: document and
worker build IDs, worker health, registration states, storage usage/cache names,
account/root status, profile/operator DIDs, spaces, and the local profile roster.
Each probe reports its own timing and error; a hung probe times out after eight
seconds. The page runs from `assets/doctor.mjs` without waiting for UI Wasm or
worker readiness and does not automatically register or update a worker.

Refresh after account or worker changes. **Copy debug bundle for agent** copies
one JSON bundle containing the current diagnostic snapshot (including probe
sources, errors and timings), up to 200 recent worker log entries with timestamps
and severity, and an optional issue/reproduction description. Expand the worker
logs on the page to review them before sharing. Copy uses the displayed snapshot;
use Refresh diagnostics to capture newer logs first.

Logs are in memory and reset when the service worker restarts. The bundle does
not capture earlier page-console history or server logs. Missing logs are
reported explicitly. Root credential IDs, delegation bytes and encryption keys
are omitted from identity projections. Known credential fields, authorization
values, token patterns and URL parameters are filtered from the bundle and its
log preview. Filtering is best-effort: emails, public identifiers and potentially
private free-form log content remain, so review before sharing. `/api/health`
remains available for direct inspection of the unfiltered worker log ring.

The worker controls check for updates or, after confirmation, unregister only
the registration covering the page. Unregister does not delete caches or local
storage; open tabs can remain controlled until closed. Visiting the normal app
registers its worker again. Worker-backed probes require a controlling worker;
without one, browser diagnostics still work and API probes explain the limit.

## Local identity and invite visits

Durable browser operations use a provider-neutral passkey root stored locally as
an exact `root → device` delegation. The top document handles identity-required
messages because passkey ceremonies cannot run in sealed guests. One typed
identity bridge turns Rust DTOs into ordinary camelCase JavaScript objects; the
serialized gate queues concurrent requests, restores focus after cancel or
failure, and replays a successful operation exactly once.

Opening an audience-open invite first installs only bounded guest authority.
“Join this space” explicitly claims to the root. Targeted invites go directly
through the durable root gate. A remote-backed join stages its authority and
content first; the replica becomes visible, guest state is cleared, backup is
started, and navigation occurs only after that stage is usable. Failed,
revoked, wrong-recipient, and unavailable joins leave no visible replica.

## Account route

`/settings` is a profile-library route rendered inside the sealed `<tonk-site>`
guest, beside the Hub. WebAuthn still runs in the top document on the
`tonk.network` RP-ID origin: the guest sends a typed registration request with a
visible anchor, and the top document owns account creation and passkey
self-link. The account flow reads the local profile DID from `/api/identify`,
sends root-signed ceremony bytes to the configured account service, then
attaches provider metadata through `/api/account/attach`; it does not replace or
own the local root.

The page fetches `GET /.well-known/tonk` once and uses its typed
`accountServiceUrl`. It never infers services from a
hostname or falls back to production for an unknown origin. A `service`
attribute remains an explicit local-test/operator override. Once attached,
background account operations use the persisted provider URL.

## Binaries

The crate produces two Wasm bin targets, both referenced from `index.html` by a
`data-bin` Trunk `rel="rust"` link:

- **`ui`** ([`src/bin/ui.rs`](./src/bin/ui.rs), `data-type="main"`): the page
  entry point. It installs the panic hook, registers every custom element the app
  uses (`tonk-sigil`, `tonk-host`, `tonk-display`, `tonk-board`, `tonk-portal`,
  `tonk-fab`, the inspector and the `<tonk-code>` JS bundle),
  then mounts the `TonkShell` Leptos component into the document body. Under debug
  builds (`trunk serve`) it also injects the dev-only `hot-swap.js` reload client;
  release builds never load it.
- **`worker`** ([`src/bin/worker.rs`](./src/bin/worker.rs), `data-type="worker"`,
  `data-bindgen-target="web"`): the service-worker module. It exposes an
  `activate()` entry that constructs `tonk_worker::TonkServiceWorker`. The static
  [`assets/service_worker.js`](./assets) imports and drives this Wasm.

## How the SPA and service worker compose

`index.html` starts one memoized registration and update check before the UI
Wasm mounts. The static `#tonk-boot` overlay stays visible until that promise
settles, and the top-document application root is not created while a worker
replacement is in flight. `updateViaCache: "none"` keeps the update job's
script fetches fresh; an explicit `ServiceWorkerRegistration.update()` starts
that job on every user-initiated warm load.

The load lifecycle has four cases:

- A first install explicitly asks the activated worker to claim the current
  document, then continues without reloading.
- An online warm load checks for a newer worker behind the boot overlay.
- A real warm replacement activates through `skipWaiting()`. Activation
  replaces the controller of already-controlled documents, and each
  update-aware page observes `controllerchange`. A page whose
  `tonk-page-build` matches the successor's `/api/health` `page` keeps running,
  and so does every guest in it: their subscriptions reconnect to the new
  worker, and a guest runs the new guest code the next time a navigation or a
  load builds it. Any other page reloads once, so the document, shell, and
  controller agree. A first-install document adopts later successors the same way.

The page build is stamped over every published resource except the guest
runtime, the lazily fetched editor bundles, and library data. Two builds with
the same page build therefore differ only in worker and guest code. The host
side of the host/guest bridge is compiled into the top page, so an unchanged
page build also means an unchanged bridge.
- An offline warm load keeps its existing controller and cached shell. A failed
  update check does not unregister the worker or clear CacheStorage, IndexedDB,
  or other local Tonk state.

Chrome activates a waiting `skipWaiting()` successor only once the outgoing
worker goes idle, and a request that lands while that worker stops restarts
it without the prompt idle deadline. So while a successor waits, a page holds
its own `/api/*` requests, and those it relays for its guests, until
`controllerchange` (at most ten seconds per successor; then they go through to
the incumbent). A restarted incumbent has lost that deadline and a repeated
`skipWaiting()` does not restore it, but any in-scope navigation does, so a
holding page loads `/api/health` in a hidden frame every second. It repeats
because a navigation that lands while the incumbent stops restarts it too.

Every incoming worker still obtains and verifies its own manifest. For each
manifest member it may reuse a response from an older final Tonk generation,
but only after hashing a clone against the incoming full SHA-256 digest. Worker
Wasm uses the same rule with its stamped digest prefix. Missing, unreadable, or
mismatched responses fall back to the existing verified `no-store` fetch, and
the selected bytes still pass through the incoming generation's staging,
publishing, and adopted-marker transaction. Older caches are read-only during
this process.

After an adopted successor begins activation, it removes obsolete caches only
when their names exactly match the Tonk final, marker, or staging-cache grammar.
Current-generation names and unrelated CacheStorage entries are retained, and
one failed deletion cannot reject activation or prevent the remaining cleanup.
An install that fails before activation therefore leaves the incumbent and its
offline data intact.

If storage pressure removes the retained root document, navigation receives a
small recovery document rather than deployment bytes fetched under the old
controller. It explicitly calls `registration.update()`, waits for a different
controller, and performs one session-guarded reload. An unchanged, unavailable,
redundant, rejected, or timed-out update leaves a visible retry action and does
not clear local state. A successfully loaded application document consumes the
recovery guard.

Static-asset routing memoizes a confirmed top-level or nested frame type per
service-worker client. API and other unconditional Rust routes bypass that
lookup; missing, unknown, or failed classification is not memoized and continues
to fail closed through Rust.

The native lifecycle harness keeps browser evidence separate. On 2026-09-02,
local Chrome runs passed coherent A-to-B adoption, two-tab controller
replacement, and evicted-root recovery with cache and IndexedDB sentinels
preserved. The same Safari A-to-B command did not reach navigation because
SafariDriver timed out creating an automation session, so Safari behavior
remains unverified rather than inferred from Chrome or the Node harness.

The activate handler does not call `clients.claim()`. Browser activation still
replaces the active worker for clients already controlled by the registration
and fires `controllerchange`; `clients.claim()` is needed only to extend control
to an otherwise-uncontrolled document, such as the page that initiated a first
install.

An explicit readiness rejection is not treated as a silent boot stall. Before
returning with the application root unmounted, the UI terminalizes the static
boot shell with “Tonk couldn’t start. Check your connection, then reload. Your
local data is safe.” Terminalization cancels automatic watchdog recovery,
clears its per-tab retry counter, and never reloads, deletes CacheStorage, or
unregisters a worker. The first terminal message wins so a more specific cause
can retain its own recovery guidance; after correcting the cause, the person
chooses when to reload. For a boot that stops making progress without producing
an explicit error, the watchdog performs at most one plain reload. A second
silent stall terminalizes with the same safe-state guidance and leaves every
cache and service-worker registration intact.

The one-shot alignment reload is guarded in `sessionStorage`; a stable load
clears the guard. During the rollout bridge every verified successor calls
`skipWaiting()`, including when the incumbent page predates this bootstrap.
A cached page from before the persistent replacement listener can therefore be
switched to the successor without automatically reloading. Its old lazy asset
URLs may fail until navigation. Later deployments are detected by the single
update check on the first warm load; there is no periodic probe or update
prompt.

The service worker is the local backend: the UI talks to it over HTTP and
listens for change notifications on a `BroadcastChannel`.

The crate's library side (see [`src/lib.rs`](./src/lib.rs)) provides the pieces the
`ui` binary wires together:

- `api`: HTTP client for the service worker's `/api/*` surface.
- `broadcast` / `watch`: `BroadcastChannel` subscription, bridged into a Leptos
  signal.
- `components`: the Leptos UI, rooted at `TonkShell` / `TonkLauncher`.
- `sync_controller`: automatic push/pull of the active repository's upstream
  branches.
- `did` / `error`: DID parsing helpers and the UI error type.

### Routing

The worker resolves paths through the profile library's `route!` records and
mounts the selected model in `<tonk-site>`. The profile branch owns `/`,
`/settings`, `/settings/link`, `/join` and `/inspector`. Space paths
mount the selected repository and branch, with `/space/:space/*subject`
preserving entity URIs containing `/`. The Rust shell owns the sealed guest,
navigation bridge, and top-document ceremonies; the schema-owned views own Hub
and settings markup.

## Build and run

Build the app with Trunk (driven through the flake):

```sh
nix develop . -c build:web     # nix build .#tonk-ui
nix develop . -c dev:web       # trunk serve, proxying /ucan/ to the access service
```

`Trunk.toml` disables Trunk's autoreload (the dev-only `hot-swap.js` taps Trunk's
change channel instead, re-seeding the standard library in place and reloading
only on a genuine Wasm change) and watches every workspace crate that contributes
to the bundle.

## Integration tests

Tests live alongside the components (`#[dialog_common::test]`, `it_*` names) and
drive a real browser. They are native-only: `TestServers::start`
([`src/helpers.rs`](./src/helpers.rs), behind the `helpers` /
`integration-tests` features) boots the access service, a Caddy web server serving
the built `dist/` (proxying `/ucan/*` to the access service), and ChromeDriver,
then hands each test a `TestEnvironment`. `TestEnvironment::driver()` opens a
WebDriver session (`thirtyfour`) against that deployment.

Because they require a built deployment plus Chrome/ChromeDriver, these tests are
excluded from the workspace Wasm test archive and run as native cargo tests with
the `integration-tests` feature:

```sh
cargo test -p tonk-ui --features integration-tests
```

Set `NO_HEADLESS` to watch the browser, or `CHROME` to point at a specific Chrome
binary.

## Duplicating a space

The Hub space menu offers **duplicate**, with an editable “Copy of …” name.
It copies the current durable `main` data, definitions, and indexed blobs into a
new space DID. Other branches, history, membership, invitations, source grants,
repository metadata, and seed-installation records are not copied. The new space
receives fresh creator ownership and follows the usual new-space sync policy.
The source must be available on this device; unreadable content fails preparation
before a new space is allocated. Storage failures after allocation can leave an
unfinished copy, reported through the existing creation receipt.

The profile `space/create` command accepts an optional `copy-from` source DID
(`xyz.tonk.command.create-space/copy-from`), mutually exclusive with `seed`.
