//! `POST /api/site` — register/update the requesting client's site.
//!
//! The site is per-tab navigation state, NOT per-query. On first load the
//! navigation predates the service worker (the page is served before the SW
//! exists), so the SW never sees a navigation `FetchEvent` for it — the page
//! must announce itself. Once controlled, the page calls `POST /api/site` with
//! its current path; the SW reads the requesting **client id**, derives the site
//! entity (`site:<client-id>`), asserts a [`Site`] `{path, anchor, replica,
//! route, concept}` on the Level-0-resolved branch's overlay, and returns the
//! site id. The page renders `<tonk-display entity={site} model=xyz.tonk/site>`; the
//! `:tonk/site` view nests into the matched `{concept}` and renders.
//!
//! The same endpoint handles navigation updates: the page re-calls it on each
//! client-side navigation, and the cardinality-one fields update in place. Read
//! queries never stamp, so a tab's displays re-querying never re-derive or
//! re-poll — the perf cost of stamping is paid once per navigation, not per read.

use ::axum::Json;
use ::axum::extract::{Request, State};
use ::axum::http::HeaderMap;
use serde::Serialize;
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
use tokio::sync::oneshot;
use tonk_handler_macros::wasm_compat;

use super::{AppState, ClientId};
use crate::TonkWorkerError;

/// The repo-token prefix naming the profile-as-repository endpoint, mirroring
/// `tonk_host::location`'s `PROFILE_PREFIX`. A site's stamped `repo` is a
/// location token a view interpolates into `with="{branch}@{repo}"`, so the
/// profile's must carry this prefix or the location parses as a named
/// repository. Duplicated rather than imported: `tonk-host` is guest-side and
/// the worker does not depend on it.
const PROFILE_LOCATION_PREFIX: &str = "profile:";

/// `POST /api/site` response: the site entity the client should render against.
#[derive(Debug, Serialize)]
pub struct SiteResponse {
    /// The site entity URI (`site:<client-id>`).
    pub site: String,
}

/// What one SW client has registered with the worker, plus whether we
/// have ever *observed it alive* in `clients.matchAll()`.
///
/// The liveness latch is the load-bearing part. Absence from
/// `matchAll()` proves a client is dead ONLY for a client we have
/// previously seen alive; for a brand-new one it equally means
/// not-born-yet. A navigation's client id is the `FetchEvent`'s
/// `resultingClientId` — the id the *future* document will get — so a
/// booting page is legitimately absent from `matchAll()` (with or
/// without `includeUncontrolled`) for its entire boot, which is exactly
/// when it stamps its site and opens its subscriptions. Sweeping on bare
/// absence therefore deletes the live page's own session out from under
/// it: its `site:` facts vanish, its subscribers are dropped, and its
/// display waits forever on a subscription nobody will ever feed.
///
/// So the sweep only ever reaps **born-then-died**: `seen_live` latched
/// true, and the client has since disappeared.
#[derive(Debug, Default, Clone)]
pub struct ClientState {
    /// Site entities this client has stamped. Tracked per client (not as
    /// a `site → client` map) because the site URI is not a function of
    /// the client: the `/site` endpoints key it `site:<client-id>`, but
    /// the page-minted `:tonk/load` command keys it `site:<uuid>`.
    pub sites: std::collections::HashSet<String>,
    /// Sites this client asked to stamp on a space the device did not hold
    /// yet, replayed by [`stamp_waiting_sites`] once the space opens.
    pub waiting: Vec<WaitingSite>,
    /// Latched once this client appeared in `clients.matchAll()`. Until
    /// then the client is presumed to be booting, never dead.
    pub seen_live: bool,
    /// Active-profile generation under which this browser document first
    /// reached a profile-scoped route. Immutable for this Client ID.
    pub context_generation: Option<u64>,
}

/// A site stamp asked for on a space this device does not hold yet.
///
/// A page opened at a space's address mounts its views before joining it,
/// so their `:tonk/load` finds no branch and no replica to stamp against.
/// Nothing asks again once the join lands, so the claim waits here instead
/// of being dropped.
#[derive(Debug, Clone)]
pub struct WaitingSite {
    site: String,
    repo: String,
    branch: String,
    path: String,
    rest: String,
    anchor: String,
}

impl WaitingSite {
    /// Whether this site waits on branch `branch` of `repo`.
    #[cfg(test)]
    pub(crate) fn waits_on(&self, repo: &str, branch: &str) -> bool {
        self.repo == repo && self.branch == branch
    }
}

/// Stamp the sites waiting on `repo`, now that the device holds it.
///
/// A stamp that still finds no replica waits again.
pub(crate) async fn stamp_waiting_sites(tonk: &crate::worker::TonkState, repo: &str) {
    let waiting: Vec<(ClientId, WaitingSite)> = {
        let mut clients = tonk.clients.write().await;
        clients
            .iter_mut()
            .flat_map(|(client, state)| {
                let (ready, rest) = std::mem::take(&mut state.waiting)
                    .into_iter()
                    .partition::<Vec<_>, _>(|waiting| waiting.repo == repo);
                state.waiting = rest;
                ready.into_iter().map(|waiting| (client.clone(), waiting))
            })
            .collect()
    };
    for (client, waiting) in waiting {
        // A replayed stamp has no invoker to tell; its failures are logged.
        let _ = stamp_site_on(
            tonk,
            &waiting.site,
            client,
            &waiting.repo,
            &waiting.branch,
            false,
            &waiting.path,
            &waiting.rest,
            waiting.anchor,
        )
        .await;
    }
}

/// Bind a browser client to the current profile generation, or reject it when
/// it was already bound before a profile transition.
pub(crate) async fn client_context_is_current(
    tonk: &crate::worker::TonkState,
    client: &ClientId,
) -> bool {
    use std::sync::atomic::Ordering;

    let generation = tonk.context_generation.load(Ordering::Acquire);
    let mut clients = tonk.clients.write().await;
    let client = clients.entry(client.clone()).or_default();
    match client.context_generation {
        Some(bound) => bound == generation,
        None => {
            client.context_generation = Some(generation);
            true
        }
    }
}

/// Shared ledger of SW client → what it registered. The stale-client
/// sweep reconciles this against `clients.matchAll()` and reaps the
/// clients that were born and have since died, dropping their site
/// overlay facts and SSE subscriptions — the GC the `site:<client-id>`
/// keying was designed for but never got.
pub type ClientRegistry =
    std::sync::Arc<tokio::sync::RwLock<std::collections::HashMap<super::ClientId, ClientState>>>;

/// Read a header as a `&str`, empty when absent or non-ASCII.
fn header<'a>(headers: &'a HeaderMap, name: &str) -> &'a str {
    headers
        .get(name)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
}

/// Register the requesting client's site: assert its [`Site`] and return the
/// site id. The client id (browser-assigned, one per document) keys the site, so
/// it is GC-able (the SW can reconcile against live clients) and needs no minted
/// uuid. Idempotent — re-calling on navigation supersedes the cardinality-one
/// fields in place.
#[wasm_compat]
pub async fn register_site(
    State(state): State<AppState>,
    headers: HeaderMap,
    request: Request,
) -> Result<Json<SiteResponse>, TonkWorkerError> {
    let client_id = request
        .extensions()
        .get::<ClientId>()
        .map(|c| c.0.clone())
        .unwrap_or_default();
    if client_id.is_empty() {
        return Err(TonkWorkerError::Router("no client id on /api/site".into()));
    }
    let site = format!("site:{client_id}");

    let path = header(&headers, "x-tonk-path").to_owned();
    let anchor = header(&headers, "x-tonk-hash").to_owned();
    let tonk = state.read().await;
    stamp_site(&tonk, &site, ClientId(client_id), &path, anchor).await;

    Ok(Json(SiteResponse { site }))
}

/// Body of a per-branch `POST .../site`: the path to record and match against
/// the branch's route table, plus an optional anchor (URL hash).
#[derive(Debug, serde::Deserialize, Default)]
pub struct SiteRequest {
    /// The path to record on the site and match against the branch's page
    /// paths. For a per-branch endpoint this is the path the caller wants
    /// routed within that branch (the branch is named in the URL, not parsed
    /// from this path).
    #[serde(default)]
    pub path: String,
    /// The active anchor (URL hash), if any.
    #[serde(default)]
    pub anchor: String,
}

/// `POST /api/repository/{repo}/branch/{branch}/site` — register the requesting
/// client's site on an explicit `(repo, branch)`, matching the body `path`
/// against that branch's route table. Unlike [`register_site`], the branch comes
/// from the request URL (like `/query` and `/transact`), not from parsing the
/// document path — so the SW does no document-path routing here.
#[wasm_compat]
pub async fn register_site_on_repo(
    State(state): State<AppState>,
    ::axum::extract::Path(path): ::axum::extract::Path<crate::router::transact::TransactPath>,
    request: Request,
) -> Result<Json<SiteResponse>, TonkWorkerError> {
    if super::names_profile(&state, &path.repo).await {
        let path = crate::router::transact::ProfileTransactPath {
            branch: path.branch,
        };
        return register_site_on_profile(State(state), ::axum::extract::Path(path), request).await;
    }
    let (site, client) = client_site(&request)?;
    let body = read_site_request(request).await?;
    // A clone, not a guard: a first-use mount can pull over the network.
    let tonk = state.read().await.clone();
    // The stamp acquires the branch; a directory-listed space this
    // device has not pulled yet is mounted first, as on every other
    // route that addresses a space by key.
    super::adopt::mount_on_first_use(&tonk, &state, &path.repo).await;
    // The route answers with the site either way; a failed stamp is logged.
    let _ = stamp_site_on(
        &tonk,
        &site,
        client,
        &path.repo,
        &path.branch,
        false,
        &body.path,
        &body.path,
        body.anchor,
    )
    .await;
    Ok(Json(SiteResponse { site }))
}

/// [`register_site_on_repo`] for the profile's own repository, which that
/// route hands a request naming it: the site is stamped as the profile's,
/// under the profile's name.
#[wasm_compat]
async fn register_site_on_profile(
    State(state): State<AppState>,
    ::axum::extract::Path(path): ::axum::extract::Path<
        crate::router::transact::ProfileTransactPath,
    >,
    request: Request,
) -> Result<Json<SiteResponse>, TonkWorkerError> {
    let (site, client) = client_site(&request)?;
    let body = read_site_request(request).await?;
    let tonk = state.read().await;
    let repo = tonk.profile_name.clone();
    // The route answers with the site either way; a failed stamp is logged.
    let _ = stamp_site_on(
        &tonk,
        &site,
        client,
        &repo,
        &path.branch,
        true,
        &body.path,
        &body.path,
        body.anchor,
    )
    .await;
    Ok(Json(SiteResponse { site }))
}

/// Derive the `site:<client-id>` entity for a request, erroring if the SW set no
/// client id (the per-tab key the site is stamped under).
fn client_site(request: &Request) -> Result<(String, ClientId), TonkWorkerError> {
    let client_id = request
        .extensions()
        .get::<ClientId>()
        .map(|c| c.0.clone())
        .unwrap_or_default();
    if client_id.is_empty() {
        return Err(TonkWorkerError::Router("no client id on /site".into()));
    }
    Ok((format!("site:{client_id}"), ClientId(client_id)))
}

/// Read and decode the [`SiteRequest`] body, defaulting to an empty path when
/// the body is absent or empty.
async fn read_site_request(request: Request) -> Result<SiteRequest, TonkWorkerError> {
    use ::axum::body::to_bytes;
    let bytes = to_bytes(request.into_body(), usize::MAX)
        .await
        .map_err(|e| TonkWorkerError::Router(format!("failed to read /site body: {e}")))?;
    if bytes.is_empty() {
        return Ok(SiteRequest::default());
    }
    serde_json::from_slice(&bytes)
        .map_err(|e| TonkWorkerError::Router(format!("invalid /site body: {e}")))
}

/// Assert the [`Site`] for `site` (a `site:<client-id>` URI) from `path` on the
/// Level-0-resolved branch's overlay: derive the replica, match the remaining
/// path against the route table, and write `{path, anchor, replica, route,
/// concept}` through the overlay builder (which schedules a poll so subscribers
/// see the change — no inline whole-branch re-poll). Best-effort: a non-space
/// path, an unacquirable branch, an absent replica, or no matched route all skip
/// stamping rather than fail registration.
/// Resolve `path` to its Level-0 branch, then stamp the site there. This is the
/// document-path-driven entry: `resolve_path` decides which repository/branch
/// the path addresses, and [`stamp_site_on`] does the branch-generic work.
///
/// Only spaces route here; the profile (`/`, `/join`) is handled by the
/// per-branch `/site` endpoint, which calls [`stamp_site_on`] directly with the
/// branch named in the request URL.
async fn stamp_site(
    tonk: &crate::worker::TonkState,
    site: &str,
    client: ClientId,
    path: &str,
    anchor: String,
) {
    use tonk_schema::{RouteTarget, resolve_path};

    let Some(RouteTarget::Space { space, rest }) = resolve_path(path) else {
        return;
    };
    // This caller reports nothing; a failed stamp is logged.
    let _ = stamp_site_on(
        tonk,
        site,
        client,
        &space.name,
        &space.branch,
        false,
        path,
        &rest,
        anchor,
    )
    .await;
}

/// Stamp a site on an explicit `(repo, branch)` — the branch-generic core,
/// independent of any document-path parsing. The caller supplies the branch
/// coordinates (from `resolve_path` for the legacy document path, or from the
/// request URL for the per-branch `/site` endpoint), the full `path` to record,
/// and the `rest` to match against that branch's page paths.
///
/// Acquires the branch, derives the replica (the branch's origin), matches the
/// route, and writes `{path, anchor, repo, branch, replica, route, concept}`
/// plus the captured route params into the session overlay. An unacquirable
/// branch or an absent replica keeps the stamp waiting for the space to
/// arrive, which is not a failure; an unparseable site, no matched route or
/// a failed overlay write is. Returns the stamped site entity on success.
#[allow(clippy::too_many_arguments)]
async fn stamp_site_on(
    tonk: &crate::worker::TonkState,
    site: &str,
    client: ClientId,
    repo: &str,
    branch_name: &str,
    profile: bool,
    path: &str,
    rest: &str,
    anchor: String,
) -> tonk_schema::invocation::Outcome {
    use tonk_schema::invocation::{Done, Failure};

    let Ok(entity): Result<dialog_corpus::Entity, _> = site.parse() else {
        return Err(Failure::new("The tab's site is not a valid entity."));
    };

    // The profile lives outside the named-repo namespace, so it is acquired
    // through `profile_repository()`, not `repository(name)`. The `repo` string
    // is still recorded on the site (the `space` field), but it does not select
    // the branch in profile mode.
    let branch = if profile {
        tonk.reactor.profile_repository().branch(branch_name)
    } else {
        tonk.reactor.repository(repo).branch(branch_name)
    };
    let waiting = WaitingSite {
        site: site.to_owned(),
        repo: repo.to_owned(),
        branch: branch_name.to_owned(),
        path: path.to_owned(),
        rest: rest.to_owned(),
        anchor: anchor.clone(),
    };
    let state = match branch.acquire(&tonk.operator).await {
        Ok(session) => session,
        Err(e) => {
            tonk_common::log!("register_site: failed to acquire branch for {path}: {e}");
            wait_for_space(tonk, &client, profile, waiting).await;
            // Deferred, not failed: the join that brings the space replays
            // the stamp, and that replay's outcome is not reported here.
            return Done::nothing();
        }
    };
    // A branch with no head has not been made yet (a tab at
    // `/space/{branch}@{did}` before `space/create-branch`): nothing on it
    // routes. Wait for it, so the command that makes it restamps this site.
    if !profile && state.handle().revision().is_none() {
        tonk_common::log!("[stamp] {site} WAITING: branch {branch_name} of {repo} has no head");
        wait_for_space(tonk, &client, profile, waiting).await;
        // Deferred, as above: the branch's making restamps the site.
        return Done::nothing();
    }

    // What an earlier release wrote routes to that release's models, which are
    // gone once it is moved. The move restamps this site.
    let moved = match profile {
        true => super::query::migrate_while_opening(tonk, branch).await,
        false => {
            let (repo, branch) = (repo.to_string(), branch_name.to_string());
            let target = super::query::QueryTarget::Space { repo, branch };
            super::query::migrate_to_show(tonk, &target).await
        }
    };
    if !profile && (moved.is_err() || state.state.waiting().is_some()) {
        tonk_common::log!("[stamp] {site} WAITING: {repo} has to be moved first");
        wait_for_space(tonk, &client, profile, waiting).await;
        return Done::nothing();
    }

    let at = TabAt {
        repo,
        branch: branch_name,
        profile,
        path,
        rest,
        anchor,
    };
    let facts = match tab_facts(tonk, &state, &entity, at).await {
        Ok(facts) => facts,
        Err(Unrouted::NoReplica) => {
            tonk_common::log!(
                "[stamp] {site} WAITING: no origin_entity (repo={repo} branch={branch_name} rest={rest})"
            );
            wait_for_space(tonk, &client, profile, waiting).await;
            // Deferred, as above: the replay's outcome is not reported here.
            return Done::nothing();
        }
        Err(Unrouted::NoPage) => {
            tonk_common::log!("[stamp] {site} SKIPPED: no route match for rest={rest:?}");
            return Err(Failure::new(format!("No route matches {rest:?}.")));
        }
    };

    // A re-stamp REPLACES this site's overlay facts, not merges into them:
    // params the new route does not capture must not survive the previous
    // navigation as stale cardinality-one values. The bare space route
    // (`/space/{id}`) captures no `{rest}`, so after visiting
    // `/space/{id}/inspector` a merge would leave `rest="inspector"` on the
    // site and the nested `<tonk-site path={rest}>` would keep routing the
    // old sub-path. Pruned only once the route matched (above), so a
    // no-match navigation still keeps the previous stamp; the write below
    // schedules the poll that lets subscribers observe the swap atomically.
    state
        .state
        .retain_overlay_entities(|overlaid| overlaid.as_str() != site);

    // Write through the overlay builder: it asserts into the session overlay and
    // schedules a poll so subscribers are notified — the request dispatcher
    // drains the poll once. Cardinality-one fields supersede in place, so a
    // navigation re-call just updates this site's path/route/concept.
    let overlay = branch.overlay().assert(facts);
    if let Err(e) = overlay.write().perform(&tonk.operator).await {
        tonk_common::log!("register_site: overlay write failed for {path}: {e}");
        Err(Failure::new(format!(
            "Could not record the page's route: {e}"
        )))
    } else {
        // Record the site against its client so the stale-client sweep can
        // drop these overlay facts once the client is provably gone. The
        // entry is created NOT-seen-live: this stamp lands while the page is
        // still booting (its client is not yet in `clients.matchAll()`), and
        // registering it as live-then-absent would let the very next sweep
        // reap the page that just announced itself.
        if !client.0.is_empty() {
            tonk.clients
                .write()
                .await
                .entry(client)
                .or_default()
                .sites
                .insert(site.to_owned());
        }
        tonk_common::log!("[stamp] {site} WROTE path={path}");
        Done::with(entity)
    }
}

/// Where a tab is: the branch it shows and the path it has open there.
struct TabAt<'a> {
    repo: &'a str,
    branch: &'a str,
    /// Whether the branch is the profile's own, which `repo` then names.
    profile: bool,
    path: &'a str,
    /// The part of `path` that is matched against the branch's pages.
    rest: &'a str,
    anchor: String,
}

/// Why there is no page to say a tab has open.
enum Unrouted {
    /// The branch names no replica of this device yet.
    NoReplica,
    /// No page of the branch is at the path.
    NoPage,
}

/// What the session says of the tab `site` that is `at` a page of `state`'s
/// branch. Nothing is written.
async fn tab_facts(
    tonk: &crate::worker::TonkState,
    state: &dialog_reactor::BranchSession,
    site: &dialog_corpus::Entity,
    at: TabAt<'_>,
) -> Result<dialog_corpus::Changes, Unrouted> {
    use dialog_corpus::Statement as _;

    let TabAt {
        repo,
        branch: branch_name,
        profile,
        path,
        rest,
        anchor,
    } = at;
    let replica = origin_entity(tonk, state).await;
    let replica = replica.ok_or(Unrouted::NoReplica)?;
    let matched = match_route(tonk, state, rest).await;
    let matched = matched.ok_or(Unrouted::NoPage)?;

    // The fixed `Site` stamp carries path/anchor/space/branch/replica/route/
    // concept; the route's captured params (`{model}`, `{entity}`, `{view}`, …)
    // are stamped alongside as `xyz.tonk.site/{name}` facts so each route model
    // picks the ones it declares — the same per-field pickup `:space/route`
    // uses for `replica`. Params are variable per route, so they ride raw claims
    // rather than the fixed `Site` struct.
    let stamp = tonk_schema::Site::new(
        site.clone(),
        path.to_owned(),
        anchor,
        repo.to_owned(),
        branch_name.to_owned(),
        replica,
        matched.page.name,
        matched.page.concept,
        tonk.active_branch.clone(),
    );
    // Beside them go the path in parts, which a page's condition reads what
    // stands in its address from, and the relation its view is held under.
    let mut facts = dialog_corpus::Changes::new();
    stamp.assert(&mut facts);
    let drawn = dialog_corpus::Value::String(matched.drawn);
    match site_claim(site, "drawn", drawn) {
        Some(claim) => claim.assert(&mut facts),
        None => tonk_common::log!("register_site: bad site drawn attribute"),
    }
    match tab_claim(site, tonk_document::paths::AT, matched.at) {
        Some(claim) => claim.assert(&mut facts),
        None => tonk_common::log!("register_site: bad path attribute"),
    }
    // Params come decoded, so both URL spellings of a value stamp the same
    // fact: `/space/did:key:z…` and its `encodeURIComponent`'d form are
    // equivalent per URL semantics.
    for (name, value) in &matched.params {
        // A link may name a model by a short name.
        let value = match name.as_str() {
            "model" => linked_model(tonk, state, value).await,
            _ => value.clone(),
        };
        match site_param_claim(site, name, &value) {
            Some(claim) => claim.assert(&mut facts),
            None => tonk_common::log!("register_site: bad site param attribute for {name}"),
        }
    }
    // Stamp the Level-0-resolved repository + branch on the site too, so a route
    // view can give its content a `<tonk-repository>`/`<tonk-branch>` context.
    // Repository-context elements (`<tonk-inspector>`) resolve
    // repo/branch by walking DOM ancestors, which the sealed guest otherwise
    // lacks. These are `as: text` site fields, hence string-typed raw claims.
    //
    // `repo` is a LOCATION TOKEN, not a bare name: it is what a view
    // interpolates into `with="{branch}@{repo}"`, and `tonk_host::Location`
    // reads a bare token as a NAMED repository. The profile lives outside the
    // named-repo namespace, so stamping its name alone sent every query and
    // transact a profile-side view built to `/api/repository/<profile>/…` — a
    // repository that does not exist. Prefixing it here is what lets one view
    // work in both contexts without knowing which it is in.
    let repo_token = if profile {
        format!("{PROFILE_LOCATION_PREFIX}{repo}")
    } else {
        repo.to_owned()
    };
    for (name, value) in [("repo", repo_token.as_str()), ("branch", branch_name)] {
        match site_param_claim(site, name, value) {
            Some(claim) => claim.assert(&mut facts),
            None => tonk_common::log!("register_site: bad site {name} attribute"),
        }
    }
    // A profile page at `/space/{segment}/…` shows a space it does not route
    // into itself: the chrome nests a site for it. Stamp which repository and
    // branch the segment names, read by the same Level 0 grammar the service
    // worker routes by, so the chrome never re-parses `{branch}@{label}:{id}`
    // out of the raw `{id}` capture (which carries all three).
    if profile && let Some((space_repo, space_branch)) = space_target(path) {
        // A branch the space lacks is reported, not made: the chrome offers
        // to make it (`space/create-branch`). The state rides the same
        // replace-on-restamp as the rest of the site, so a restamp after the
        // branch exists drops it.
        let missing = branch_missing(tonk, &space_repo, &space_branch).await;
        let mut fields = vec![
            ("space-repo", space_repo.as_str()),
            ("space-branch", space_branch.as_str()),
        ];
        if missing {
            fields.push((SPACE_BRANCH_STATE, MISSING_BRANCH));
        }
        for (name, value) in fields {
            match site_param_claim(site, name, value) {
                Some(claim) => claim.assert(&mut facts),
                None => tonk_common::log!("register_site: bad site {name} attribute"),
            }
        }
    }
    Ok(facts)
}

/// What the session says of the tab `site` while it has `path` open on the
/// branch of `state`, for one who asks how things were there. `None` where
/// no page is at it. The session itself is not told.
pub(super) async fn tab_at(
    tonk: &crate::worker::TonkState,
    state: &dialog_reactor::BranchSession,
    site: &dialog_corpus::Entity,
    target: &super::query::QueryTarget,
    path: &str,
) -> Option<dialog_corpus::Changes> {
    use super::query::QueryTarget;
    let (repo, branch, profile) = match target {
        QueryTarget::Space { repo, branch } => (repo, branch, false),
        QueryTarget::Profile { branch } => (&tonk.profile_name, branch, true),
    };
    let at = TabAt {
        repo,
        branch,
        profile,
        path,
        rest: path,
        anchor: String::new(),
    };
    tab_facts(tonk, state, site, at).await.ok()
}

/// The relation of the model a path names on `state`'s branch. The one place a
/// short name is looked up: links people kept say `table`, or a name of their
/// own from before relations.
async fn linked_model(
    tonk: &crate::worker::TonkState,
    state: &dialog_reactor::BranchSession,
    name: &str,
) -> String {
    let stack = state.state.stack();
    let library = tonk_library::declares;
    match tonk_document::names::linked(stack, library, name, &tonk.operator).await {
        Ok(relation) => relation,
        Err(error) => {
            tonk_common::log!("the model {name} is not looked up: {error}");
            name.to_owned()
        }
    }
}

/// Keep a stamp that found no space to land on, so the join that brings the
/// space replays it. A later claim for the same site replaces it. The
/// profile is always present, and a stamp without a client has no one to
/// serve, so neither waits.
async fn wait_for_space(
    tonk: &crate::worker::TonkState,
    client: &ClientId,
    profile: bool,
    waiting: WaitingSite,
) {
    if profile || client.0.is_empty() {
        return;
    }
    let mut clients = tonk.clients.write().await;
    let state = clients.entry(client.clone()).or_default();
    state.waiting.retain(|held| held.site != waiting.site);
    state.waiting.push(waiting);
}

/// The site field saying why the branch a tab's space segment names cannot be
/// shown (`:space/missing-branch` in `profile.clj`).
pub(super) const SPACE_BRANCH_STATE: &str = "space-branch-state";

/// [`SPACE_BRANCH_STATE`] for a branch the space does not have.
const MISSING_BRANCH: &str = "missing";

/// Whether `branch` is one `repo` lacks: the space is on this device, its
/// default branch has a head, and `branch` has none.
///
/// A space still arriving (no head on its default branch either) is not
/// missing a branch, it is missing altogether, which the chrome already
/// tells apart from the directory row. Reads storage only: no branch is
/// opened through the reactor, so asking does not cache an empty session.
pub(super) async fn branch_missing(
    tonk: &crate::worker::TonkState,
    repo: &str,
    branch: &str,
) -> bool {
    use dialog_repository::RepositoryExt as _;

    if branch == super::DEFAULT_BRANCH {
        return false;
    }
    let Ok(repository) = tonk
        .profile
        .space(repo)
        .load()
        .perform(&tonk.operator)
        .await
    else {
        return false;
    };
    let has_head = |name: &str| {
        let reference = repository.branch(name);
        async move { reference.load().perform(&tonk.operator).await.is_ok() }
    };
    has_head(super::DEFAULT_BRANCH).await && !has_head(branch).await
}

/// Drop the missing-branch state from `site` on the profile branch
/// `profile_branch`, once the branch it named exists: the chrome's panel
/// goes, and the nested site, restamped by [`stamp_waiting_sites`], shows
/// the branch.
pub(super) async fn clear_missing_branch(
    tonk: &crate::worker::TonkState,
    profile_branch: &str,
    site: &dialog_corpus::Entity,
) {
    let Some(claim) = site_param_claim(site, SPACE_BRANCH_STATE, MISSING_BRANCH) else {
        return;
    };
    let write = tonk
        .reactor
        .profile_repository()
        .branch(profile_branch)
        .overlay()
        .retract(claim)
        .write()
        .perform(&tonk.operator)
        .await;
    if let Err(error) = write {
        tonk_common::log!("clear_missing_branch: overlay write failed for {site}: {error}");
    }
}

/// The repository and branch a `/space/{segment}/…` path addresses, by the
/// Level 0 grammar ([`tonk_schema::resolve_path`]); `None` for any other path.
pub(super) fn space_target(path: &str) -> Option<(String, String)> {
    match tonk_schema::resolve_path(path)? {
        tonk_schema::RouteTarget::Space { space, .. } => Some((space.name, space.branch)),
        tonk_schema::RouteTarget::Profile => None,
    }
}

/// The fact that the path of `site` holds `value` as its variable `name`, for
/// a page that reads it by that name. `entity` is one, and the rest are
/// texts. `None` if the name makes no attribute, or the value is no entity.
fn site_param_claim(
    site: &dialog_corpus::Entity,
    name: &str,
    value: &str,
) -> Option<crate::router::claim::RawClaim> {
    use dialog_corpus::{Entity, Value};

    let is = match name {
        // Entity-typed route-model fields.
        "entity" => Value::Entity(value.parse::<Entity>().ok()?),
        // Text-typed route-model fields (model name, view name) and anything else.
        _ => Value::String(value.to_owned()),
    };
    site_claim(site, name, is)
}

/// The fact that the field `name` of `site` is `is`.
fn site_claim(
    site: &dialog_corpus::Entity,
    name: &str,
    is: dialog_corpus::Value,
) -> Option<crate::router::claim::RawClaim> {
    tab_claim(site, &format!("xyz.tonk.site/{name}"), is)
}

/// The fact that `relation` of the tab `site` is `is`.
fn tab_claim(
    site: &dialog_corpus::Entity,
    relation: &str,
    is: dialog_corpus::Value,
) -> Option<crate::router::claim::RawClaim> {
    // Cardinality-one: a navigation must SUPERSEDE the prior value, not pile up
    // a new fact per visited route (else a stale `model`/`entity`/`view` lingers).
    Some(crate::router::claim::RawClaim {
        the: relation.parse().ok()?,
        of: site.clone(),
        is,
        policy: dialog_corpus::Cardinality::One,
    })
}

/// Run the [`Load`](tonk_schema::command::Load) command — the
/// transact-driven replacement for the `POST /api/.../site` endpoint.
///
/// A `<tonk-site>` asserts a transient `:tonk/load { this: site:<uuid>, path }`
/// through the regular transact API; its ancestor `<tonk-repository>` /
/// `<tonk-branch>` annotate the origin repo/branch, so the commit lands on the
/// branch the tab routes against. This provider reads `this`/`path` from the
/// command and `repo`/`branch` from [`CommandEnv::origin`](crate::router::CommandEnv::origin),
/// then runs [`stamp_site_on`] — matching `path` against that branch's page
/// paths and stamping the `:tonk/site` (+ captured params) onto `this` in the
/// branch overlay. A profile-branch commit carries an empty `origin.repo` (see
/// `transact_profile`), which is exactly the `profile` flag `stamp_site_on` wants.
#[dialog_capability::provider]
impl dialog_capability::Provider<tonk_schema::command::Load> for crate::router::CommandEnv {
    async fn execute(
        &self,
        command: tonk_schema::command::Load,
    ) -> tonk_schema::invocation::Outcome {
        // `this` is the site entity to stamp, `path` the route-relative
        // path to match + record.
        let site = command.this.to_string();
        let path = command.path;
        // An empty `origin.repo` means the commit landed on the profile
        // branch (the profile is outside the named-repo namespace). A load
        // that was relayed names the branch it was sent for, the profile's
        // by its key.
        let repo = self.origin().repo.clone();
        let branch = self.origin().branch.clone();
        let profile = repo.is_empty() || super::names_profile(self.state(), &repo).await;
        // The site entity here is page-minted (`site:<uuid>`), so the
        // commit's origin is what names the client the stamp serves.
        // An absent client leaves the site unregistered — its facts then
        // outlive the client (the pre-sweep behaviour) rather than being
        // attributed to the wrong one.
        let client = self
            .origin()
            .client
            .clone()
            .unwrap_or(crate::router::ClientId(String::new()));
        dialog_common::log!(
            "command Load site={} path={} repo={} branch={} profile={}",
            site,
            path,
            repo,
            branch,
            profile
        );

        // Profile main taking over an account's content has no route table
        // until the pull lands, so matching now would find nothing and keep
        // the tab's previous stamp: a person who navigated during sign-in
        // would land where they were, not where they went. The stamp waits
        // for the branch instead, off this command, which the page does not
        // await and would otherwise hold for the length of the pull.
        if profile {
            let (hydration, waits) = {
                let tonk = self.state().read().await;
                let waits = branch == tonk.active_branch && tonk.profile_hydration.in_progress();
                (tonk.profile_hydration.clone(), waits)
            };
            if waits {
                let state = self.state().clone();
                crate::r#async::detach(async move {
                    // Two navigations during the take-over both wait; the
                    // later is where the person meant to go.
                    if hydration.defer_load(&site).await {
                        let tonk = state.read().await;
                        // Nothing follows a `:tonk/load` (it is untracked),
                        // so a stamp that fails after the wait is logged.
                        if let Err(failure) =
                            stamp_load(&tonk, &site, client, repo, &branch, profile, &path).await
                        {
                            tonk_common::log!("deferred stamp of {site} failed: {failure}");
                        }
                    }
                });
                // Accepted: the stamp lands once the take-over is done.
                return tonk_schema::invocation::Done::nothing();
            }
            hydration.overtake_load(&site);
        }
        let tonk = self.state().read().await;
        stamp_load(&tonk, &site, client, repo, &branch, profile, &path).await
    }
}

/// The stamp a [`Load`](tonk_schema::command::Load) asks for.
async fn stamp_load(
    tonk: &crate::worker::TonkState,
    site: &str,
    client: ClientId,
    repo: String,
    branch: &str,
    profile: bool,
    path: &str,
) -> tonk_schema::invocation::Outcome {
    // In profile mode the origin carries no repo at all, but the stamp
    // records a `profile:<name>` location token — and a nameless
    // `profile:` is not a location. Fill the name from the worker's own
    // profile, which is what the per-branch endpoint already stamps.
    let repo = if profile {
        tonk.profile_name.clone()
    } else {
        repo
    };
    // The command's `path` is already the route-relative path the tab
    // routes (a nested `<tonk-site path={rest}>`), so it is both the
    // recorded `path` and the `rest` matched against the route table.
    stamp_site_on(
        tonk,
        site,
        client,
        &repo,
        branch,
        profile,
        path,
        path,
        String::new(),
    )
    .await
}

/// The existing dialog [`Replica`](dialog_repository::schema::Replica) entity for
/// this device's `(profile, subject)` on the branch — the entity `tonk/replica`
/// and `tonk:binder` live on. Queried (not derived) so it stays correct even if
/// tonk's and dialog's hashing drift. `None` if no replica is on the branch yet.
pub(super) async fn origin_entity(
    tonk: &crate::worker::TonkState,
    state: &dialog_reactor::BranchSession,
) -> Option<dialog_corpus::Entity> {
    use dialog_query::{Output as _, Query, Term};
    use dialog_repository::schema::replica::{Peer, Subject};
    use dialog_repository::schema::{DidExt as _, Replica};

    let subject = state.handle().of().this();
    let profile = tonk.profile.did().this();

    let replicas: Vec<Replica> = state
        .handle()
        .query()
        .select(Query::<Replica> {
            this: Term::var("this"),
            subject: Term::from(Subject(subject)),
            peer: Term::from(Peer(profile)),
        })
        .perform(&tonk.operator)
        .try_vec()
        .await
        .unwrap_or_default();

    replicas.into_iter().next().map(|replica| replica.this)
}

/// Match `rest` (the Level 1 remaining path) against the paths the branch
/// holds ([`Paths`](tonk_document::paths::Paths)). `None` when no page is there
/// or the branch cannot be read.
async fn match_route(
    tonk: &crate::worker::TonkState,
    state: &dialog_reactor::BranchSession,
    rest: &str,
) -> Option<tonk_document::paths::Opened> {
    match tonk_document::paths::Paths::of(state.handle(), &tonk.operator).await {
        Ok(paths) => paths.open(rest),
        Err(error) => {
            tonk_common::log!("match_route: the paths are not read: {error}");
            None
        }
    }
}

/// The name of the page [`match_route`] picks for `rest`, for tests outside this
/// module that need the router's real answer.
#[cfg(test)]
pub(super) async fn matched_route(
    tonk: &crate::worker::TonkState,
    state: &dialog_reactor::BranchSession,
    rest: &str,
) -> Option<dialog_corpus::Entity> {
    match_route(tonk, state, rest)
        .await
        .map(|matched| matched.page.name)
}

/// End-to-end: the paths a branch that installed a library holds, resolved
/// through `match_route`. Which path wins is tested in `tonk_document::paths`.
#[cfg(all(test, target_arch = "wasm32", target_os = "unknown"))]
mod match_route_tests {
    use wasm_bindgen_test::wasm_bindgen_test_configure;
    wasm_bindgen_test_configure!(run_in_service_worker);

    /// Install core plus `library` the way creation does, author `authored`
    /// on top if given, and resolve `path` through the real router to the
    /// model it mounts.
    async fn resolve(library: &str, authored: Option<&str>, path: &str) -> Option<String> {
        let space = crate::router::library::document(crate::router::library::SPACE).await;
        let space = space.expect("the space's library");

        let (app, state, _lsp) =
            crate::router::api_router_with_state(crate::router::tests::test_state().await);
        let key = crate::router::tests::put_repo(&app, "route-e2e").await;
        let tonk = state.read().await;

        crate::router::repository::install_fresh_seed(
            &tonk,
            &key,
            "main",
            format!("{space}\n{library}"),
            &[],
        )
        .await
        .expect("the library installs");

        if let Some(authored) = authored {
            let branch = tonk.reactor.repository(&key).branch("main");
            crate::router::evaluate::write_on(&tonk, branch, authored.to_owned()).await;
        }

        let session = tonk
            .reactor
            .repository(&key)
            .branch("main")
            .acquire(&tonk.operator)
            .await
            .expect("main acquires");
        super::match_route(&tonk, &session, path)
            .await
            .map(|matched| matched.page.concept.to_string())
    }

    /// A page at `/probe`, under the name `name`.
    fn page(name: &str) -> String {
        format!(
            "(assert (:{name}/page :page/path* '[:probe]))\n\
             (view/html (?tab :{name}/page ?view)\n  (?tab :route/path [:probe])\n  \
             (?view = [:p {name:?}]))"
        )
    }

    /// A page a library ships opens at its path.
    #[dialog_common::test]
    async fn it_resolves_a_page_the_library_ships() {
        assert_eq!(
            resolve(&page("library"), None, "/probe").await.as_deref(),
            Some("concept.library/page:")
        );
    }

    /// A page a library ships loses to the space's own at the same path.
    #[dialog_common::test]
    async fn it_prefers_the_spaces_page_over_the_librarys() {
        assert_eq!(
            resolve(&page("library"), Some(&page("own")), "/probe")
                .await
                .as_deref(),
            Some("concept.own/page:"),
        );
    }
}

#[cfg(all(test, target_arch = "wasm32", target_os = "unknown"))]
mod tests {
    use ::axum::body::Body;
    use ::axum::http::{Request, StatusCode};
    use tower::ServiceExt as _;

    use crate::router::tests::test_state;
    use crate::router::{ClientId, api_router_with_state};

    #[cfg(target_arch = "wasm32")]
    use wasm_bindgen_test::wasm_bindgen_test_configure;
    #[cfg(target_arch = "wasm32")]
    wasm_bindgen_test_configure!(run_in_browser);

    /// The `xyz.tonk.site/{field}` value stamped for `client`, read back
    /// through `endpoint`'s query route.
    async fn stamped_field(
        app: &::axum::Router,
        client: &str,
        field: &str,
        endpoint: &str,
    ) -> Option<String> {
        // `concept` is an entity-typed site field; the rest read as text.
        let as_type = if field == "concept" { "Entity" } else { "Text" };
        let query = format!(
            r#"{{"predicate":{{"with":{{"{field}":{{"the":"xyz.tonk.site/{field}","as":"{as_type}","cardinality":"one"}}}}}},"terms":{{"this":"site:{client}","{field}":{{"?":{{"name":"{field}"}}}}}}}}"#
        );
        let mut request = Request::builder()
            .method("POST")
            .uri(endpoint.to_owned())
            .header("content-type", "application/json")
            .body(Body::from(query))
            .unwrap();
        request.extensions_mut().insert(ClientId(client.to_owned()));
        let response = app.clone().oneshot(request).await.unwrap();
        let body = ::axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let rows: serde_json::Value = serde_json::from_slice(&body).ok()?;
        rows.as_array()?
            .first()?
            .get("fields")?
            .get(field)?
            .as_str()
            .map(str::to_owned)
    }

    /// The site's stamped `repo` — the location token a view interpolates.
    async fn stamped_repo(app: &::axum::Router, client: &str, endpoint: &str) -> Option<String> {
        stamped_field(app, client, "repo", endpoint).await
    }

    use crate::router::evaluate::write_on;
    use crate::router::library::{PROFILE, SPACE, document};

    #[dialog_common::test]
    async fn it_stamps_a_resolvable_repo_token_on_the_profile_branch() {
        let (app, state, _lsp) = api_router_with_state(test_state().await);
        {
            let tonk = state.read().await;
            // Without its route for `/` the stamp is skipped.
            let branch = tonk.reactor.profile_repository().branch("main");
            write_on(&tonk, branch, document(PROFILE).await.unwrap()).await;
        }

        let mut request = Request::builder()
            .method("POST")
            .uri("/api/repository/profile:tonk/branch/main/site")
            .header("content-type", "application/json")
            .body(Body::from(r#"{"path":"/"}"#))
            .unwrap();
        request
            .extensions_mut()
            .insert(ClientId("probe".to_owned()));
        let response = app.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);

        let repo = stamped_repo(
            &app,
            "probe",
            "/api/repository/profile:tonk/branch/main/query",
        )
        .await
        .expect("the profile site stamps a repo field");
        assert!(
            repo.starts_with("profile:"),
            "stamped repo {repo:?} must be a `profile:<name>` location token, not a bare name: \
             a `with=\"{{branch}}@{{repo}}\"` template built from it otherwise addresses a named \
             repository that does not exist"
        );
    }

    /// A site stamped on a NAMED space records the bare repository key — the
    /// same location token it always did. The profile prefix must not leak
    /// into the space path, or every space view's `with="{branch}@{repo}"`
    /// would address the profile endpoint instead of its own repository.
    #[dialog_common::test]
    async fn it_stamps_a_bare_repo_token_on_a_named_space() {
        let (app, state, _lsp) = api_router_with_state(test_state().await);
        // A branchless `{}` create: the worker seeds nothing, so this test
        // drives the seed itself and the repo exists to seed onto.
        let created = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("PUT")
                    .uri("/api/repository/space")
                    .header("content-type", "application/json")
                    .body(Body::from("{}"))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(created.status(), StatusCode::CREATED);
        let body = ::axum::body::to_bytes(created.into_body(), usize::MAX)
            .await
            .unwrap();
        let info: serde_json::Value = serde_json::from_slice(&body).unwrap();
        let key = info["name"]
            .as_str()
            .expect("the create returns a key")
            .to_owned();
        {
            let tonk = state.read().await;
            let branch = tonk.reactor.repository(&key).branch("main");
            write_on(&tonk, branch, document(SPACE).await.unwrap()).await;
        }

        let mut request = Request::builder()
            .method("POST")
            .uri(format!("/api/repository/{key}/branch/main/site"))
            .header("content-type", "application/json")
            .body(Body::from(r#"{"path":"/"}"#))
            .unwrap();
        request
            .extensions_mut()
            .insert(ClientId("space-probe".to_owned()));
        let response = app.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);

        let repo = stamped_repo(
            &app,
            "space-probe",
            &format!("/api/repository/{key}/branch/main/query"),
        )
        .await
        .expect("the space site stamps a repo field");
        assert_eq!(
            repo, key,
            "a named space stamps its bare repository key, unprefixed"
        );
    }

    #[dialog_common::test]
    async fn it_stamps_the_model_a_short_link_names() {
        let (app, state, _lsp) = api_router_with_state(test_state().await);
        // A branchless `{}` create: the worker seeds nothing, so this test
        // drives the seed itself and the repo exists to seed onto.
        let created = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("PUT")
                    .uri("/api/repository/space")
                    .header("content-type", "application/json")
                    .body(Body::from("{}"))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(created.status(), StatusCode::CREATED);
        let body = ::axum::body::to_bytes(created.into_body(), usize::MAX)
            .await
            .unwrap();
        let info: serde_json::Value = serde_json::from_slice(&body).unwrap();
        let key = info["name"]
            .as_str()
            .expect("the create returns a key")
            .to_owned();
        {
            let tonk = state.read().await;
            let branch = tonk.reactor.repository(&key).branch("main");
            let own = "(concept :garden/board :the app.garden/board :as {:title text})";
            let library = document(SPACE).await.unwrap();
            write_on(&tonk, branch, format!("{library}\n{own}")).await;
        }

        let endpoint = format!("/api/repository/{key}/branch/main");
        for (path, model) in [
            ("/board", "app.garden/board"),
            ("/table", "xyz.tonk/table"),
            ("/id:oak@garden%2Fboard", "app.garden/board"),
            ("/id:oak@xyz.tonk/table!ui", "xyz.tonk/table"),
        ] {
            let mut request = Request::builder()
                .method("POST")
                .uri(format!("{endpoint}/site"))
                .header("content-type", "application/json")
                .body(Body::from(serde_json::json!({ "path": path }).to_string()))
                .unwrap();
            request
                .extensions_mut()
                .insert(ClientId("link-probe".to_owned()));
            let response = app.clone().oneshot(request).await.unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            let query = format!("{endpoint}/query");
            let stamped = stamped_field(&app, "link-probe", "model", &query).await;
            assert_eq!(stamped.as_deref(), Some(model), "{path}");
        }
    }

    /// A notebook installed on a PROFILE resolves its route and hands its view
    /// a location that addresses the profile endpoint.
    ///
    /// This is the whole point: `notebook.clj` is written once, and its route
    /// view mounts `<tonk-display with="{branch}@{repo}">`. The guest does not
    /// know or care whether it is in a profile or a named space — it only
    /// interpolates the site's fields. So the `repo` the site stamps has to be
    /// a location token that reaches the branch the notebook actually lives on.
    #[dialog_common::test]
    async fn it_resolves_a_notebook_route_installed_on_a_profile() {
        let (app, state, _lsp) = api_router_with_state(test_state().await);
        {
            let tonk = state.read().await;
            // The profile library first (it declares the shared `view` /
            // `route` concepts), then the notebook on top — the install a
            // author performs to get a notebook onto their profile.
            for library in [PROFILE, "/library/notebook.clj"] {
                let branch = tonk.reactor.profile_repository().branch("main");
                write_on(&tonk, branch, document(library).await.unwrap()).await;
            }
        }

        let mut request = Request::builder()
            .method("POST")
            .uri("/api/repository/profile:tonk/branch/main/site")
            .header("content-type", "application/json")
            .body(Body::from(r#"{"path":"/notebook"}"#))
            .unwrap();
        request.extensions_mut().insert(ClientId("nb".to_owned()));
        let response = app.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);

        // The notebook index route matched, so the notebook's own model is
        // what the shell mounts rather than the profile's `/{*rest}`
        // fallback.
        let concept = stamped_field(
            &app,
            "nb",
            "concept",
            "/api/repository/profile:tonk/branch/main/query",
        )
        .await
        .expect("the notebook route stamps a concept");
        // What `/` resolves to is the profile's Hub; `/notebook` must NOT be
        // that, and must not be the not-found fallback either.
        let home = {
            let mut request = Request::builder()
                .method("POST")
                .uri("/api/repository/profile:tonk/branch/main/site")
                .header("content-type", "application/json")
                .body(Body::from(r#"{"path":"/"}"#))
                .unwrap();
            request
                .extensions_mut()
                .insert(ClientId("nb-home".to_owned()));
            let response = app.clone().oneshot(request).await.unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            stamped_field(
                &app,
                "nb-home",
                "concept",
                "/api/repository/profile:tonk/branch/main/query",
            )
            .await
            .expect("the home route stamps a concept")
        };
        assert_eq!(home, "xyz.tonk/hub:", "the profile's `/` is the Hub");
        assert_ne!(
            concept, home,
            "/notebook on a profile must match the notebook index route, not the Hub"
        );
        assert_ne!(
            concept, "xyz.tonk/not-found:",
            "/notebook on a profile must not fall through to not-found"
        );
        assert_eq!(
            concept, "xyz.tonk.notebook/index-route:",
            "/notebook on a profile mounts the notebook index's pinned model"
        );

        // And the location its view builds reaches the profile endpoint.
        let repo = stamped_repo(&app, "nb", "/api/repository/profile:tonk/branch/main/query")
            .await
            .expect("the notebook route stamps a repo");
        let branch = stamped_field(
            &app,
            "nb",
            "branch",
            "/api/repository/profile:tonk/branch/main/query",
        )
        .await
        .expect("the notebook route stamps a branch");
        let with = format!("{branch}@{repo}");
        assert!(
            with.starts_with("main@profile:") && with.len() > "main@profile:".len(),
            "the notebook view's `with` ({with:?}) must address the profile endpoint \
             with a named profile, not a repository"
        );
    }
}

#[cfg(all(test, not(all(target_arch = "wasm32", target_os = "unknown"))))]
mod load_outcome_tests {
    /// A page on a space of 0.5 gets no route of 0.5, whose model is gone
    /// after the move: it waits, and is routed once the space is moved.
    #[dialog_common::test]
    async fn it_routes_a_page_once_its_space_is_converted() {
        let _trial = dialog_reactor::trial::helpers::as_of(dialog_reactor::trial::Build::Trial);
        use crate::router::query::{QueryTarget, move_when_reached};
        use tonk_schema::prelude::DidExt as _;

        let state = crate::router::command::tests::native::test_state().await;
        let space = crate::router::transact::tests::space_of_an_earlier_release(&state).await;
        let repo = space.repo_key().to_owned();
        let tab = super::ClientId("tab".to_owned());
        let site = "site:tab";
        let stamped = async || {
            let tonk = state.read().await;
            let clients = tonk.clients.read().await;
            let tab = clients.get(&tab).expect("the tab is known");
            let waits = tab.waiting.iter().any(|site| site.waits_on(&repo, "main"));
            (waits, tab.sites.contains(site))
        };
        {
            let tonk = state.read().await;
            let page = String::new();
            let load = super::stamp_site_on(
                &tonk,
                site,
                tab.clone(),
                &repo,
                "main",
                false,
                "/",
                "/",
                page,
            );
            load.await.expect("it waits, which is no failure");
        }
        assert_eq!(stamped().await, (true, false));

        crate::router::library::convert_space(&space);
        let branch = "main".to_owned();
        let target = QueryTarget::Space {
            repo: repo.clone(),
            branch,
        };
        let (page, _frames) = tokio::sync::mpsc::unbounded_channel();
        move_when_reached(&state, &target, &page)
            .await
            .expect("it is moved");
        assert_eq!(stamped().await, (false, true));
    }

    use crate::router::command::tests::native::test_state;
    use crate::router::{ClientId, CommandEnv, CommandOrigin};

    /// Run `Load` for `site` at `path`, from `origin`.
    async fn load(
        state: &crate::router::AppState,
        origin: CommandOrigin,
        site: &str,
        path: &str,
    ) -> tonk_schema::invocation::Outcome {
        let env = CommandEnv::new(state.clone(), origin);
        let command = tonk_schema::command::Load {
            this: site.parse().unwrap(),
            path: path.to_owned(),
        };
        dialog_capability::Provider::<tonk_schema::command::Load>::execute(&env, command).await
    }

    /// A load on the profile stamps the tab's site and names it.
    ///
    /// The failing paths (no route matches, an overlay write fails) are
    /// not reachable natively: the profile's library routes `/{*rest}`,
    /// so every path matches, and a space this device does not hold
    /// defers the stamp, which [`a_load_on_a_missing_space_waits`] pins.
    #[dialog_common::test]
    async fn a_load_on_the_profile_names_the_stamped_site() {
        let state = test_state().await;
        let origin = CommandOrigin {
            branch: crate::router::repository::PROFILE_BRANCH.to_owned(),
            client: Some(ClientId("tab-load".to_owned())),
            ..CommandOrigin::default()
        };
        let outcome = load(&state, origin, "site:tab-load", "/settings").await;
        assert_eq!(
            outcome,
            tonk_schema::invocation::Done::with("site:tab-load".parse().unwrap())
        );
        let tonk = state.read().await;
        let clients = tonk.clients.read().await;
        assert!(
            clients
                .get(&ClientId("tab-load".to_owned()))
                .is_some_and(|client| client.sites.contains("site:tab-load"))
        );
    }

    /// A load on a space this device does not hold yet is deferred, not
    /// failed: nothing is stamped, and the site waits for the space.
    #[dialog_common::test]
    async fn a_load_on_a_missing_space_waits() {
        let state = test_state().await;
        let origin = CommandOrigin {
            repo: "no-such-space".to_owned(),
            branch: "main".to_owned(),
            client: Some(ClientId("tab-wait".to_owned())),
        };
        let outcome = load(&state, origin, "site:tab-wait", "/").await;
        assert_eq!(outcome, tonk_schema::invocation::Done::nothing());
        let tonk = state.read().await;
        let clients = tonk.clients.read().await;
        let client = clients.get(&ClientId("tab-wait".to_owned()));
        assert!(client.is_none_or(|client| client.sites.is_empty()));
    }
}
