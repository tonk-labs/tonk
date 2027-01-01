//! Repository create route.
//!
//! `PUT /api/repository/{repo}` always creates a fresh repository. The
//! repository's identity is its credential's `did:key`; the `{repo}`
//! path segment is only a display label. Every create mints a new
//! identity, so there is never a create-time collision — two spaces may
//! share a label. The response carries the new repository's routing key
//! (the DID suffix), which the UI routes by.

use dialog_capability::Subject;
use dialog_effects::Use;
use std::collections::HashMap;

use ::axum::{
    Json,
    body::Bytes,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
};
use dialog_corpus::Fact;
use dialog_credentials::Ed25519Signer;
use dialog_query::{Output as _, Query, Term};
use dialog_repository::{
    ConnectedReplica, Repository, RepositoryExt as _, Revision, SiteAddress, Upstream,
};
use dialog_ucan::UcanDelegation;
use dialog_ucan_core::DelegationChain;
use dialog_varsig::{Did, Principal};
use serde::{Deserialize, Serialize};
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
use tokio::sync::oneshot;
use tonk_account::prefix::SPACE_ROOT_SITE_PREFIX;
use tonk_common::log;
use tonk_document::{Document, Says, Stored};
use tonk_handler_macros::wasm_compat;
use tonk_schema::invocation::{Done, Failure, Outcome};
use tonk_schema::prelude::DidExt as _;
use tonk_schema::{
    Branch as MetaBranch, Invitation, InvitedVia, MemberName, MemberRole, Membership, Remote,
    RemoteExecution, Replica, RepositoryName, SeedKind, SpaceDescription, SpaceStatus,
    TrackingBranch,
};
use url::Url;
use zeroize::Zeroizing;

use super::{AppState, library};

mod duplication;
use crate::{Notification, RepositoryError, TonkWorkerError, broadcast, worker::TonkState};

/// Name of the device-local meta branch every *space* repository has
/// alongside its content branch. It stores local bookkeeping — the
/// local [`Replica`] record, remotes config, and branch enumeration —
/// that must never replicate (see [`tonk_schema`]).
pub(crate) const META_BRANCH: &str = "meta";

/// The profile repository's content branch — the device-local hub
/// bookkeeping (space directory, account facts) every route reads.
///
/// Named alongside [`META_BRANCH`], which carries the profile's replica
/// record and branch enumeration. The profile once had only this
/// branch; `ensure_profile_meta_branch` gives it the same content/meta
/// split a space repository has.
pub(crate) const PROFILE_BRANCH: &str = "main";

/// Configuration for a single remote.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RemoteConfiguration {
    /// The remote's site address (serialized `SiteAddress`).
    pub address: SiteAddress,
    /// Optional subject DID for the remote repository. Defaults to
    /// this repository's DID if omitted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subject: Option<Did>,
    /// Explicit immutable-artifact relay for invitation revocations.
    #[serde(
        default,
        rename = "revocationUrl",
        skip_serializing_if = "Option::is_none"
    )]
    pub revocation_url: Option<Url>,
}

impl RemoteConfiguration {
    /// Build a remote config from its address.
    pub fn new(address: impl Into<SiteAddress>) -> Self {
        Self {
            address: address.into(),
            subject: None,
            revocation_url: None,
        }
    }

    /// Override the subject DID — by default the remote's subject
    /// is the same as the local repository's DID.
    pub fn subject(mut self, subject: Did) -> Self {
        self.subject = Some(subject);
        self
    }

    /// Attach the explicit immutable-artifact relay.
    pub fn revocation_url(mut self, revocation_url: Url) -> Self {
        self.revocation_url = Some(revocation_url);
        self
    }
}

/// Upstream wiring for a branch, pointing at a remote branch.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct UpstreamConfiguration {
    /// The remote's local name (e.g. `"origin"`).
    pub remote: String,
    /// The branch name on that remote.
    pub branch: String,
}

impl UpstreamConfiguration {
    /// Build an upstream config pointing at `{remote}/{branch}`.
    pub fn new(remote: impl Into<String>, branch: impl Into<String>) -> Self {
        Self {
            remote: remote.into(),
            branch: branch.into(),
        }
    }
}

/// Configuration / state for a single branch.
///
/// Same type is used for write (PUT body) and read (GET/PUT
/// response) — the server ignores `revision` on input and fills
/// it on output. Both fields serialize as `null` when absent so
/// the wire shape is consistent.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct BranchConfiguration {
    /// Upstream wiring, or `null` if the branch has no upstream.
    #[serde(default)]
    pub upstream: Option<UpstreamConfiguration>,
    /// The branch's current revision, or `null` if it has no
    /// commits. Server-populated; ignored on incoming PUT bodies.
    #[serde(default)]
    pub revision: Option<Revision>,
}

impl BranchConfiguration {
    /// Attach an upstream pointing at `{remote}/{branch}`.
    pub fn upstream(mut self, remote: impl Into<String>, branch: impl Into<String>) -> Self {
        self.upstream = Some(UpstreamConfiguration::new(remote, branch));
        self
    }
}

/// Configuration for creating/updating a repository.
///
/// Serialized as the body of `PUT /api/repository/{repo}`.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct RepositoryConfiguration {
    /// Remotes to create, keyed by local name.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub remote: HashMap<String, RemoteConfiguration>,
    /// Branches to create, keyed by branch name.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub branch: HashMap<String, BranchConfiguration>,
}

impl RepositoryConfiguration {
    /// Add (or replace) a remote entry.
    pub fn remote(mut self, name: impl Into<String>, config: RemoteConfiguration) -> Self {
        self.remote.insert(name.into(), config);
        self
    }

    /// Add (or replace) a branch entry.
    pub fn branch(mut self, name: impl Into<String>, config: BranchConfiguration) -> Self {
        self.branch.insert(name.into(), config);
        self
    }
}

/// One member of a repository, assembled from the roster facts on
/// the meta branch. `did` is the member profile's did:key URI (the
/// meta entity, used directly as a `<tonk-sigil>` seed). `invited_by`
/// is the inviter's did:key, which the UI resolves to a name against
/// the member list; `None` for the founder and self-invites.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemberInfo {
    /// The member profile's did:key URI.
    pub did: String,
    /// The member's published display name, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Whether this member is the active profile.
    pub is_self: bool,
    /// The inviter's did:key, when provenance was recorded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub invited_by: Option<String>,
}

/// Read-side view of a repository.
///
/// Returned by `GET /api/repository/{repo}` and `PUT
/// /api/repository/{repo}` (on create). The shape mirrors the write
/// configuration but adds the observable fields — identifier DIDs
/// and per-branch revision state.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RepositoryInfo {
    /// The repository's routing key (the DID suffix it's addressable
    /// at). The URL segment routes resolve through this; identity, not
    /// label.
    pub name: String,
    /// The user-typed display label, read from the repository's own
    /// `tonk/repository` name on its content branch (the cross-device
    /// source of truth). Distinct from `name`: two spaces may share a
    /// label, but each has a unique routing key.
    pub label: String,
    /// The repository's own DID.
    pub subject: Did,
    /// The operator's DID (ephemeral session key).
    pub operator: Did,
    /// The profile's DID (long-lived identity).
    pub profile: Did,
    /// Branches probed so far. Today only `main` is probed if it
    /// exists; other branches don't appear even if they're on disk.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub branch: HashMap<String, BranchConfiguration>,
    /// Remotes referenced by probed branches. Today only the
    /// remote that `main.upstream` points at is included.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub remote: HashMap<String, RemoteConfiguration>,
    /// The repository's members, read from the synced content branch.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub members: Vec<MemberInfo>,
}

/// Create a repository with optional remote and branch configuration.
///
/// Semantics:
/// - Always creates a fresh repository with a freshly minted identity.
///   The `{repo}` path segment is the display label; the repository's
///   routing key is its credential's DID suffix. There is no create-time
///   collision — two spaces may share a label.
/// - On success, delegates repository access to the current profile,
///   sets up any remotes from the body, creates each listed branch,
///   and wires up upstream tracking when specified.
/// - Returns `201 Created` with a [`RepositoryInfo`] body whose `name`
///   is the new routing key.
#[wasm_compat]
pub async fn put_repository(
    State(state): State<AppState>,
    Path(display_name): Path<String>,
    _headers: HeaderMap,
    body_bytes: Bytes,
) -> Result<(StatusCode, Json<RepositoryInfo>), TonkWorkerError> {
    log!("PUT /api/repository/{}", display_name);

    // Parse body manually so JSON errors return our structured
    // `TonkWorkerError::Router` (JSON body) rather than axum's
    // default plain-text `JsonRejection`.
    let configuration = if body_bytes.is_empty() {
        RepositoryConfiguration::default()
    } else {
        serde_json::from_slice(&body_bytes)
            .map_err(|e| TonkWorkerError::Router(format!("Invalid request body: {}", e)))?
    };

    let tonk = state.write().await;

    // Create the repository and everything that comes with it —
    // delegation, remotes, branches, upstreams, meta facts. This
    // records the replica in the profile with `status: blank` (see
    // `record_replica_in_profile`), so the Hub card appears in its
    // installing state right away. The display label is seeded into the
    // repository's own `tonk/repository` concept; the routing key is the
    // new repository's DID suffix, derived from the returned handle.
    let repository = create_repository(&tonk, &display_name, &configuration).await?;
    let subject = repository.did();
    let key = subject.repo_key().to_owned();
    let info = build_repository_info(&tonk, &key, &repository).await;

    // A space created with a remote in this one shot is not escrowed for
    // cross-device restore: the account-holder create flow attaches its
    // remote through `enable_sync_inner` (which does escrow it), never
    // this path, so only non-UI callers reach here with a remote. Backing
    // it up would need the sync URL recovered from the parsed
    // configuration; left as a follow-up. Fails open — the space works
    // locally, it just will not follow the user to another device.

    // Seed asynchronously, then flip the replica to `initialized`.
    // Seeding the standard library is the slow part (~seconds of
    // prolly-tree commits); doing it inline would block this response
    // and starve the page's asset/Web Awesome loads on the single SW
    // thread. Instead we return now and seed in the background, then
    // stamp `status: initialized` so the Hub card settles. The reactor
    // re-polls the profile subscription on that commit, so the card
    // updates without the page polling.
    //
    // The spawned task takes an owned `AppState` (the lock is released
    // when `tonk` drops at the end of this scope) and re-acquires it.
    let created = (*tonk).clone();
    drop(tonk);
    provision_created_space(&created, &subject).await;
    let branches: Vec<String> = configuration.branch.keys().cloned().collect();
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    spawn_seed(state, display_name, key, subject, branches);
    #[cfg(not(target_arch = "wasm32"))]
    seed_and_initialize(&state, &display_name, None, &key, &subject, &branches).await?;

    Ok((StatusCode::CREATED, Json(info)))
}

/// `text` without the blanks around it, where that leaves any.
fn given(text: Option<String>) -> Option<String> {
    let text = text?.trim().to_string();
    (!text.is_empty()).then_some(text)
}

/// Whether the create asked to stay where it is. One that says nothing of it
/// takes its creator into the new space.
fn stays(open: Option<&str>) -> bool {
    matches!(open.map(str::trim), Some("false" | "0"))
}

/// The default display label for a space created without a user-typed
/// name. The create forms carry it in a hidden `name` input (the wizard
/// no longer asks for a name up front); the handler uniquifies it
/// against the existing space labels via [`next_untitled_label`], and
/// the user renames the space later (the FAB's inline editable /
/// `tonk/rename-repository`).
const UNTITLED: &str = "Untitled";

/// Pick the first free untitled label: `Untitled`, then `Untitled 2`,
/// `Untitled 3`, … — the smallest ordinal no existing label already
/// uses. Only exact `Untitled` / `Untitled <n>` labels count as taken;
/// anything else (user-typed names, key fallbacks) is ignored.
fn next_untitled_label<I>(existing: I) -> String
where
    I: IntoIterator<Item = String>,
{
    let taken: std::collections::HashSet<u64> = existing
        .into_iter()
        .filter_map(|label| {
            let label = label.trim();
            if label == UNTITLED {
                return Some(1);
            }
            label
                .strip_prefix(UNTITLED)
                .and_then(|rest| rest.strip_prefix(' '))
                .and_then(|ordinal| ordinal.parse::<u64>().ok())
                .filter(|ordinal| *ordinal >= 2)
        })
        .collect();
    let mut ordinal = 1;
    while taken.contains(&ordinal) {
        ordinal += 1;
    }
    if ordinal == 1 {
        UNTITLED.to_string()
    } else {
        format!("{UNTITLED} {ordinal}")
    }
}

/// The display labels of every space the profile owns, read from each
/// repository's own `tonk/repository` concept (the same source the Hub
/// renders). Used by the create handler to uniquify the untitled label.
///
/// Best-effort: a replica whose repo can't be loaded is skipped (its
/// [`repository_label`] key fallback wouldn't match the untitled
/// pattern anyway), so a single broken space never blocks a create.
async fn existing_space_labels(state: &AppState) -> Vec<String> {
    use tonk_schema::domain::replica::Profile as ProfileEntity;

    let tonk = state.read().await;
    let profile_entity = tonk.profile.did().this();

    let meta = match tonk
        .reactor
        .profile_repository()
        .branch(&tonk.active_branch)
        .acquire(&tonk.operator)
        .await
    {
        Ok(meta) => meta,
        Err(e) => {
            log!("existing_space_labels: profile meta acquire failed: {e}");
            return Vec::new();
        }
    };

    let rows: Vec<Replica> = meta
        .handle()
        .query()
        .select(Query::<Replica> {
            this: Term::var("this"),
            subject: Term::var("subject"),
            profile: Term::from(ProfileEntity(profile_entity.clone())),
            kind: Term::var("kind"),
        })
        .perform(&tonk.operator)
        .try_vec()
        .await
        .unwrap_or_default();

    let mut labels = Vec::new();
    for replica in rows {
        if replica.kind != Replica::repository_kind() {
            continue;
        }
        let Ok(did) = replica.subject.0.to_string().parse::<Did>() else {
            continue;
        };
        let key = did.repo_key().to_owned();
        match tonk
            .profile
            .space(&key)
            .load()
            .perform(&tonk.operator)
            .await
        {
            Ok(repository) => labels.push(repository_label(&tonk, &repository, &key).await),
            Err(e) => log!("existing_space_labels: repository '{key}' not loadable: {e}"),
        }
    }
    labels
}

/// Run the "New space" form (`space/create`).
///
/// The repository is **always created** with a freshly minted identity
/// (`create_space_inner` returns its routing key), then, if a remote was
/// given, attached best-effort via [`enable_sync_inner`] to that key.
/// The `name` is only a display label; two spaces may share it. The
/// create wizard doesn't ask for one — its hidden input carries the
/// [`UNTITLED`] sentinel, which is uniquified against the existing space
/// labels ([`next_untitled_label`]) so consecutive creates read
/// "Untitled", "Untitled 2", …. Once the space is created and seeded, a
/// `navigate` message goes back to the originating client so the creator
/// lands inside the new space. A remote/auth failure leaves a working
/// local space, retryable from the topbar.
///
/// Only the profile branch may mint: creating a space is a profile-space
/// capability, and a content branch asserting the same shape (including
/// the legacy topbar `space/enable-sync` form, which used to mint a
/// fresh space as a side effect) is refused rather than trusted.
#[dialog_capability::provider]
impl dialog_capability::Provider<tonk_schema::command::CreateSpace> for crate::router::CommandEnv {
    async fn execute(&self, request: tonk_schema::command::CreateSpace) -> Outcome {
        execute_create_space(self.clone(), request).await
    }
}

/// A progress state entity a provider names by URI, such as
/// `status:creating-space`.
fn progress(uri: &str) -> dialog_corpus::Entity {
    uri.parse().expect("a progress state is a valid entity URI")
}

async fn execute_create_space(
    env: crate::router::CommandEnv,
    request: tonk_schema::command::CreateSpace,
) -> Outcome {
    let receipt = request.this;
    let name = request.name;
    let remote = given(request.remote);
    let description = given(request.description);
    let seed = given(request.seed);
    let copy_from = request.copy_from.map(|space| space.to_string());
    if !env.from_profile() {
        log!(
            "CreateSpace ignored: origin '{}' is not the profile branch — \
                 a space cannot mint spaces",
            env.origin().repo
        );
        return Err(Failure::new(
            "spaces can only be created from the profile, not from inside a space",
        ));
    }

    // The create wizard no longer asks for a name: its hidden
    // `name` input carries the `Untitled` sentinel (a blank name
    // from an older form gets the same treatment). Uniquify it
    // against the existing space labels so consecutive creates
    // read "Untitled", "Untitled 2", … — the user renames later.
    let name = if name.trim().is_empty() || name.trim() == UNTITLED {
        next_untitled_label(existing_space_labels(env.state()).await)
    } else {
        name
    };
    log!(
        "command CreateSpace name={} remote={:?} seed={:?}",
        name,
        remote,
        seed
    );

    // A seed is fetched and checked before anything is created, so one that
    // cannot be used fails the create instead of leaving a space without the
    // definitions it was made for.
    if request.template.is_some() && (seed.is_some() || copy_from.is_some()) {
        report_space_creation(
            env.state(),
            &receipt,
            "failed",
            "Choose either a template, seed, or duplicate source.",
        )
        .await;
        return Err(Failure::new(
            "Choose either a template, seed, or duplicate source.",
        ));
    }
    let applied = match request.template.as_ref().or(seed.as_ref()) {
        None => None,
        Some(reference) => match prepare_seed(
            &env.state().read().await.clone(),
            reference,
            request.template.is_some(),
        )
        .await
        {
            Ok(syntax) => Some(syntax),
            Err(error) => {
                log!(
                    "CreateSpace '{}': seed {} refused: {}",
                    name,
                    reference,
                    error
                );
                report_space_creation(
                    env.state(),
                    &receipt,
                    "failed",
                    &format!("Couldn't use those definitions: {error}"),
                )
                .await;
                return Err(Failure::new(format!(
                    "Couldn't use those definitions: {error}"
                )));
            }
        },
    };

    // Read and validate the source before allocating a new identity. Never
    // combine a copy with a seed that could overwrite its application.
    let copy = match &copy_from {
        Some(source) => {
            let result = if seed.is_some() {
                Err(RepositoryError::Internal(
                    "A duplicate cannot also have a seed URL".into(),
                ))
            } else {
                let tonk = env.state().read().await.clone();
                duplication::prepare(&tonk, source).await
            };
            match result {
                Ok(copy) => Some(copy),
                Err(error) => {
                    report_space_creation(
                        env.state(),
                        &receipt,
                        "failed",
                        &format!("Couldn't copy this space: {error}"),
                    )
                    .await;
                    return Err(Failure::new(format!("Couldn't copy this space: {error}")));
                }
            }
        }
        None => None,
    };

    // 1. Always create local-only first, so the space appears
    //    whether or not a remote was given (and never vanishes on
    //    a remote failure). The create mints a fresh identity and
    //    returns its routing key.
    env.task()
        .status(progress("status:creating-space"), "Creating the space")
        .await;
    let created = match copy {
        Some(copy) => duplication::create(env.state(), &name, copy).await,
        None => create_space_inner(env.state(), &name, description.as_deref()).await,
    };
    let key = match created {
        Ok(key) => key,
        Err(error) => {
            log!("CreateSpace '{}' failed: {}", name, error);
            report_space_creation(
                env.state(),
                &receipt,
                "failed",
                "Couldn't finish creating the space. Check your spaces before trying again.",
            )
            .await;
            return Err(Failure::new(
                "Couldn't finish creating the space. Check your spaces before trying again.",
            ));
        }
    };

    // The standard library is in; the seed goes on top of it, before the
    // creator is taken into the space.
    if let Some(seed) = applied {
        let applied = {
            let tonk = env.state().read().await;
            write_seed(&tonk, &key, &seed).await
        };
        if let Err(error) = applied {
            log!("CreateSpace '{}': seed failed: {}", key, error);
            report_space_creation(
                env.state(),
                &receipt,
                "failed",
                &format!("The space was created, but its definitions couldn't be added: {error}"),
            )
            .await;
            return Err(Failure::new(format!(
                "The space was created, but its definitions couldn't be added: {error}"
            )));
        }
    }

    crate::router::navigate::notify_analytics(
        env.client(),
        tonk_worker_api::AnalyticsEvent::SpaceCreated {
            space: key.clone(),
            template: request.template,
        },
    );

    // 2. The space is created and seeded — drop the creator into
    //    it. Same page-capability channel as the join redirect: a
    //    `{ type: "navigate", href }` posted to the originating
    //    client. Fired before the remote attach so the navigation
    //    doesn't wait on the network; the attach continues in the
    //    worker regardless.
    let href = format!("/space/{key}");
    if !stays(request.open.as_deref()) {
        crate::router::navigate::notify_navigate(env.client(), &href);
    }
    report_space_creation(env.state(), &receipt, "created", &href).await;
    // Navigation must not wait for every Hub subscription to re-query.
    // The seed and initialized status are already committed at this point.
    {
        let tonk = env.state().read().await;
        tonk.reactor.run_scheduled_polls(&tonk.operator).await;
    }

    // 3. If the form carried a remote, attach it best-effort to
    //    the identity just created. A failure here just leaves it
    //    local-only — retryable from the topbar's Enable sync.
    // A blank remote used to mean local-only, which the account
    // directory now advertises account-wide as a space no other
    // device can ever replicate. With an ACTIVE account, the
    // account's own sync remote is the natural default — the
    // same access service the account DB syncs through; the
    // relay resolves from the remote's origin as usual.
    //
    // Without one, no default: the access service serves only an
    // active customer's subjects, so defaulting a remote here
    // would wire an upstream that 403s on every presign. The
    // space stays local until the user asks to share it, which
    // is where provisioning belongs.
    // The endpoint comes from the account's own registration
    // fact, not from the signed descriptor and not from the
    // page's `https://{origin}/ucan/` guess: registration is
    // where the account learned which access service it is a
    // customer of, so that is the one answer every attach path
    // reads.
    let remote = match remote {
        Some(remote) => Some(remote),
        None => {
            let tonk = env.state().read().await;
            if super::customer::is_active(&tonk).await {
                account_sync_remote(&tonk).await
            } else {
                None
            }
        }
    };
    let space = key.parse::<dialog_corpus::Entity>().ok();
    if remote.is_some() {
        env.task()
            .status(progress("status:connecting-sync"), "Connecting it to sync")
            .await;
    }
    if let Some(remote) = remote
        && let Err(error) = enable_sync_inner(env.state(), &key, &remote).await
    {
        log!("CreateSpace '{}': remote attach failed: {}", key, error);
        // The space is there and works locally; what failed is the sync
        // that was asked for or defaulted, so the outcome says that much.
        return Err(Failure::new(
            "The space was created, but sync couldn't be set up. Turn it on from the space.",
        ));
    }
    match space {
        Some(space) => Done::with(space),
        None => Done::nothing(),
    }
}

/// Fetch and check the seed at `reference` against the standard library a
/// new space is seeded with first. See [`super::seed::prepare`].
async fn prepare_seed(tonk: &TonkState, reference: &str, template: bool) -> Result<String, String> {
    if template {
        super::seed::prepare_template(tonk, reference).await
    } else {
        super::seed::prepare(tonk, reference).await
    }
}

/// Write `text`, a seed already checked on the library, on the content
/// branch of space `key`, which holds the library.
async fn write_seed(tonk: &TonkState, key: &str, text: &str) -> Result<(), RepositoryError> {
    let failed = |error: String| RepositoryError::Internal(error);
    let session = tonk
        .reactor
        .repository(key)
        .branch(CONTENT_BRANCH)
        .acquire(&tonk.operator)
        .await
        .map_err(|error| failed(error.to_string()))?;
    let stack = session.state.stack();
    let _committing = session.transactor().lock().await;
    let document = Document::check(stack, text, &tonk.operator).await;
    let document = document.map_err(|error| failed(error.to_string()))?;
    document
        .commit(
            stack,
            dialog_corpus::Changes::new(),
            |_, _| false,
            &tonk.operator,
        )
        .await
        .map_err(|error| failed(error.to_string()))?;
    session.poll(&tonk.operator).await;
    Ok(())
}

/// Per-command feedback is local overlay state, never account data. A fresh
/// command entity keeps simultaneous tabs and retries from sharing a result.
async fn report_space_creation(
    state: &AppState,
    receipt: &dialog_corpus::Entity,
    status: &str,
    detail: &str,
) {
    let tonk = state.read().await;
    if let Err(error) = tonk
        .reactor
        .profile_repository()
        .branch(&tonk.active_branch)
        .overlay()
        .assert(
            dialog_query::the!("xyz.tonk.space-creation/status")
                .of(receipt.clone())
                .is(status.to_owned())
                .cardinality(dialog_query::Cardinality::One),
        )
        .assert(
            dialog_query::the!("xyz.tonk.space-creation/detail")
                .of(receipt.clone())
                .is(detail.to_owned())
                .cardinality(dialog_query::Cardinality::One),
        )
        .write()
        .perform(&tonk.operator)
        .await
    {
        log!("CreateSpace: failed to publish result: {error}");
    }
}

async fn report_profile_rename(
    state: &AppState,
    receipt: &dialog_corpus::Entity,
    status: &str,
    detail: &str,
) {
    let tonk = state.read().await;
    if let Err(error) = tonk
        .reactor
        .profile_repository()
        .branch(&tonk.active_branch)
        .overlay()
        .assert(
            dialog_query::the!("xyz.tonk.profile-rename/status")
                .of(receipt.clone())
                .is(status.to_owned())
                .cardinality(dialog_query::Cardinality::One),
        )
        .assert(
            dialog_query::the!("xyz.tonk.profile-rename/detail")
                .of(receipt.clone())
                .is(detail.to_owned())
                .cardinality(dialog_query::Cardinality::One),
        )
        .write()
        .perform(&tonk.operator)
        .await
    {
        log!("ProfileRename: failed to publish result: {error}");
    }
}

/// The Hub's rename dialog waits on this receipt to close or show why not.
async fn report_repository_rename(
    state: &AppState,
    receipt: &dialog_corpus::Entity,
    status: &str,
    detail: &str,
) {
    let tonk = state.read().await;
    if let Err(error) = tonk
        .reactor
        .profile_repository()
        .branch(&tonk.active_branch)
        .overlay()
        .assert(
            dialog_query::the!("xyz.tonk.repository-rename/status")
                .of(receipt.clone())
                .is(status.to_owned())
                .cardinality(dialog_query::Cardinality::One),
        )
        .assert(
            dialog_query::the!("xyz.tonk.repository-rename/detail")
                .of(receipt.clone())
                .is(detail.to_owned())
                .cardinality(dialog_query::Cardinality::One),
        )
        .write()
        .perform(&tonk.operator)
        .await
    {
        log!("RenameRepository: failed to publish result: {error}");
    }
}

/// Run the [`Invite`] command.
///
/// When the FAB's share control (`<tonk-share>`) dispatches a transient
/// [`Invite`], this provider generates a fresh membership keypair, delegates
/// the *target* repository's access to its DID, base58-encodes the
/// resulting delegation chain, and asserts a durable [`Authorization`] fact
/// keyed by that DID on the repository's content branch (`main`). It then
/// asserts the private seed as a [`Credential`] into the reactor's session
/// overlay (never replicated). The share view joins the two via
/// `:tonk/invitation` and assembles the final URL.
///
/// The target is the fact-named space when the FAB's routeless,
/// profile-dispatched share claim named one, else the dispatch origin
/// (the shape every existing space's frozen `:tonk/invite` descriptor
/// still dispatches). A content branch naming a DIFFERENT space is
/// refused — see [`CommandEnv::may_target_space`](crate::router::CommandEnv::may_target_space).
///
/// [`Invite`]: tonk_schema::command::Invite
/// [`Authorization`]: tonk_schema::command::Authorization
/// [`Credential`]: tonk_schema::command::Credential
#[dialog_capability::provider]
impl dialog_capability::Provider<tonk_schema::command::Invite> for crate::router::CommandEnv {
    async fn execute(&self, request: tonk_schema::command::Invite) -> Outcome {
        execute_invite(self.clone(), request).await
    }
}

async fn execute_invite(
    env: crate::router::CommandEnv,
    request: tonk_schema::command::Invite,
) -> Outcome {
    use tonk_schema::prelude::DidExt as _;

    let repo_name = request
        .space
        .and_then(|space| space.to_string().parse::<dialog_varsig::Did>().ok())
        .map(|did| did.repo_key().to_owned())
        .unwrap_or_else(|| env.origin().repo.clone());
    // The triggering click's timestamp, echoed onto a refusal so a
    // later resubscribe can tell this refusal from a replay of an
    // older one — see `publish_share_blocked`.
    let time = request.time;

    if repo_name.is_empty() {
        log!("Invite: no target space (no fact, empty origin), skipping");
        return Err(Failure::new("there is no space to share"));
    }
    if !env.may_target_space(&repo_name) {
        log!(
            "Invite ignored: origin '{}' may not mint an invite for '{}'",
            env.origin().repo,
            repo_name
        );
        return Err(Failure::new(
            "a space can only share itself, not another space",
        ));
    }
    log!("command Invite repo={}", repo_name);

    // A pass that attached a remote leaves the space ready but
    // unminted, so run once more. Bounded to a single retry: the
    // second pass either mints or refuses for a reason attaching
    // cannot fix.
    let outcome = match run_invite(&env, &repo_name, time).await {
        Ok(RunInvite::Attached) => match run_invite(&env, &repo_name, time).await {
            Err(error) => {
                log!(
                    "Invite for repo '{}' failed after attaching: {}",
                    repo_name,
                    error
                );
                Err(error)
            }
            settled => settled,
        },
        Err(error) => {
            log!("Invite for repo '{}' failed: {}", repo_name, error);
            Err(error)
        }
        settled => settled,
    };
    match outcome {
        Ok(RunInvite::Minted(space)) => Done::with(space),
        Ok(RunInvite::Refused(reason)) => Err(Failure::new(reason)),
        // A second pass that attached again: nothing was minted.
        Ok(RunInvite::Attached) => Err(Failure::new(
            "sync was set up for the space, but no invite was made yet",
        )),
        Err(error) => Err(Failure::new(format!("couldn't make an invite: {error}"))),
    }
}

/// Mint an account-scoped handoff for the originating space.
#[dialog_capability::provider]
impl dialog_capability::Provider<tonk_schema::command::AgentHandoff> for crate::router::CommandEnv {
    async fn execute(&self, request: tonk_schema::command::AgentHandoff) -> Outcome {
        execute_agent_handoff(self, request.space, false).await
    }
}

/// Mint another account-scoped handoff, whether or not the session has one.
#[dialog_capability::provider]
impl dialog_capability::Provider<tonk_schema::command::NewAgentInvite>
    for crate::router::CommandEnv
{
    async fn execute(&self, request: tonk_schema::command::NewAgentInvite) -> Outcome {
        execute_agent_handoff(self, request.space, true).await
    }
}

async fn execute_agent_handoff(
    env: &crate::router::CommandEnv,
    space: Option<dialog_corpus::Entity>,
    fresh: bool,
) -> Outcome {
    let repo = space
        .and_then(|space| space.to_string().parse::<dialog_varsig::Did>().ok())
        .map(|did| did.repo_key().to_owned())
        .unwrap_or_else(|| env.origin().repo.clone());
    if repo.is_empty() || !env.may_target_space(&repo) {
        log!(
            "agent handoff ignored: origin '{}' may not target '{}'",
            env.origin().repo,
            repo
        );
        return Err(Failure::new(
            "a space can only connect tools to itself, not to another space",
        ));
    }
    if let Err(error) = run_agent_handoff(env, fresh, &repo).await {
        log!("agent handoff failed: {error}");
        return Err(Failure::new(format!(
            "couldn't make a tool connection invite: {error}"
        )));
    }
    // A handoff that could not be made still finishes `Ok`, having
    // published why in its state row, so the outcome is read from there.
    agent_handoff_outcome(env, &repo).await
}

/// What the handoff state just published for `repo` says came of it: done
/// when its status is `ready`, else a failure carrying that status, which is
/// written for a person to read. The link is never part of the outcome.
async fn agent_handoff_outcome(env: &crate::router::CommandEnv, repo: &str) -> Outcome {
    let Ok(subject) = repo.parse::<Did>() else {
        return Err(Failure::new("the space's identity is not a DID"));
    };
    let tonk = env.state().read().await;
    let branch = match tonk
        .reactor
        .repository(repo)
        .branch(CONTENT_BRANCH)
        .acquire(&tonk.operator)
        .await
    {
        Ok(branch) => branch,
        Err(error) => {
            return Err(Failure::new(format!(
                "couldn't read the tool connection state: {error}"
            )));
        }
    };
    let rows: Vec<tonk_schema::command::AgentHandoffState> = match branch
        .state
        .stack()
        .query()
        .select(Query::<tonk_schema::command::AgentHandoffState> {
            this: Term::from(subject.this()),
            status: Term::var("status"),
            link: Term::var("link"),
            account: Term::var("account"),
        })
        .perform(&tonk.operator)
        .try_vec()
        .await
    {
        Ok(rows) => rows,
        Err(error) => {
            return Err(Failure::new(format!(
                "couldn't read the tool connection state: {error}"
            )));
        }
    };
    match rows.into_iter().next() {
        Some(state) if state.status.0 == "ready" => Done::with(subject.this()),
        Some(state) => Err(Failure::new(state.status.0)),
        None => Err(Failure::new("no tool connection invite was made")),
    }
}

#[cfg(not(feature = "connection-invites"))]
async fn publish_agent_handoff(
    tonk: &TonkState,
    repo: &str,
    subject: &Did,
    account: &Did,
    status: String,
    link: String,
) -> Result<(), TonkWorkerError> {
    use tonk_schema::prelude::DidExt as _;
    tonk.reactor
        .repository(repo)
        .branch(CONTENT_BRANCH)
        .overlay()
        .assert(tonk_schema::command::AgentHandoffState {
            this: subject.this(),
            status: status.into(),
            link: link.into(),
            account: account.this().into(),
        })
        .write()
        .perform(&tonk.operator)
        .await
        .map_err(|error| {
            TonkWorkerError::Internal(format!("failed to publish handoff: {error}"))
        })?;
    Ok(())
}

#[cfg(feature = "connection-invites")]
async fn publish_connection_invite(
    tonk: &TonkState,
    repo: &str,
    subject: &Did,
    account: &Did,
    mode: &str,
    status: String,
    link: String,
) -> Result<(), TonkWorkerError> {
    tonk.reactor
        .repository(repo)
        .branch(CONTENT_BRANCH)
        .overlay()
        .assert(tonk_schema::command::AgentHandoffState {
            this: subject.this(),
            status: status.into(),
            link: link.into(),
            account: account.this().into(),
        })
        .assert(
            dialog_query::the!("xyz.tonk.agent-handoff/mode")
                .of(subject.this())
                .is(mode.to_owned())
                .cardinality(dialog_query::Cardinality::One),
        )
        .write()
        .perform(&tonk.operator)
        .await
        .map_err(|error| {
            TonkWorkerError::Internal(format!("failed to publish agent invite state: {error}"))
        })?;
    Ok(())
}

/// Match a receipt to the invitation issued on this device without adding
/// notification state to replicated space content.
#[cfg(feature = "connection-invites")]
async fn publish_connection_receipt(
    tonk: &TonkState,
    repo: &str,
    subject: &Did,
    grant_id: &str,
) -> Result<(), TonkWorkerError> {
    tonk.reactor
        .repository(repo)
        .branch(CONTENT_BRANCH)
        .overlay()
        .assert(
            dialog_query::the!("xyz.tonk.agent-handoff/receipt")
                .of(subject.this())
                .is(format!("id:tonk:agent-connection:{grant_id}"))
                .cardinality(dialog_query::Cardinality::One),
        )
        .write()
        .perform(&tonk.operator)
        .await
        .map_err(|error| TonkWorkerError::Internal(error.to_string()))?;
    Ok(())
}

async fn run_agent_handoff(
    env: &crate::router::CommandEnv,
    _fresh: bool,
    repo: &str,
) -> Result<(), TonkWorkerError> {
    #[cfg(feature = "connection-invites")]
    {
        return run_connection_invite_for(env, _fresh, repo).await;
    }
    #[cfg(not(feature = "connection-invites"))]
    agent_invitations_unavailable(env, repo).await
}

// Only fingerprints live here: the bearer stays exclusively in the reactor
// overlay. The marker also excludes matching facts supplied by space content.
#[cfg(feature = "connection-invites")]
struct ReadyConnectionInvite {
    state: std::sync::Weak<crate::StateLock<TonkState>>,
    subject: Did,
    issuer: [u8; 32],
    link: [u8; 32],
}

#[cfg(feature = "connection-invites")]
static CONNECTION_ISSUANCE: tokio::sync::Mutex<Vec<ReadyConnectionInvite>> =
    tokio::sync::Mutex::const_new(Vec::new());

#[cfg(feature = "connection-invites")]
fn connection_remote_recovery(
    reason: super::create_invite::RemoteRefusal,
) -> (&'static str, &'static str) {
    use super::create_invite::RemoteRefusal;
    match reason {
        RemoteRefusal::NeedsAccount => {
            ("account", "create an account or sign in to connect a tool")
        }
        RemoteRefusal::NeedsActivation => {
            ("activation", "verify your email before connecting a tool")
        }
        RemoteRefusal::NotSynced => ("sync", "turn on sync so the tool can access this space"),
        RemoteRefusal::Suspended => ("unavailable", "this account’s sync service is suspended"),
        RemoteRefusal::UnshareableRemote => (
            "unavailable",
            "this space’s sync server does not support invitations",
        ),
    }
}

#[cfg(feature = "connection-invites")]
fn connection_invite_recovery(error: &TonkWorkerError) -> (&'static str, &'static str) {
    match error {
        TonkWorkerError::RootRequired => {
            ("account", "create an account or sign in to connect a tool")
        }
        TonkWorkerError::Forbidden(_) => (
            "denied",
            "ask the space owner for permission to connect a tool",
        ),
        TonkWorkerError::NotFound(_) => (
            "unavailable",
            "tool connections are not available for this space",
        ),
        TonkWorkerError::Upstream { code, status, .. } => match code.as_deref() {
            Some("CustomerInactive") => {
                ("activation", "verify your email before connecting a tool")
            }
            Some("UnknownCustomer") => {
                ("account", "create an account or sign in to connect a tool")
            }
            Some("CustomerSuspended") => {
                ("unavailable", "this account’s sync service is suspended")
            }
            Some("Forbidden" | "Unauthorized" | "ConsumerProvided") => (
                "denied",
                "the sync service refused access; check permissions with the space owner",
            ),
            _ if *status == 401 || *status == 403 => (
                "denied",
                "the sync service refused access; check permissions with the space owner",
            ),
            _ => ("retry", "could not reach the sync service; try again"),
        },
        _ => ("retry", "could not create the invitation; try again"),
    }
}

#[cfg(all(feature = "connection-invites", test))]
async fn run_connection_invite(
    env: &crate::router::CommandEnv,
    fresh: bool,
) -> Result<(), TonkWorkerError> {
    let repo = env.origin().repo.clone();
    run_connection_invite_for(env, fresh, &repo).await
}

#[cfg(feature = "connection-invites")]
async fn run_connection_invite_for(
    env: &crate::router::CommandEnv,
    fresh: bool,
    repo: &str,
) -> Result<(), TonkWorkerError> {
    let mut issued = CONNECTION_ISSUANCE.lock().await;
    issued.retain(|entry| entry.state.strong_count() > 0);
    let (subject, expected, sync_remote) = {
        let tonk = env.state().read().await;
        let repository = tonk
            .profile
            .space(repo)
            .load()
            .perform(&tonk.operator)
            .await
            .map_err(|error| TonkWorkerError::Internal(error.to_string()))?;
        let subject = repository.did();
        if let Err(error) = require_real_space(&tonk, &subject).await {
            log!("agent invite target refused: {error}");
            return publish_connection_invite(
                &tonk,
                repo,
                &subject,
                &tonk.profile.did(),
                "unavailable",
                "tool connections are not available for this space".into(),
                String::new(),
            )
            .await;
        }
        let expected = match super::identity::local_root(&tonk).await {
            Ok(root) => root,
            Err(error) => {
                log!("agent invite identity unavailable: {error}");
                return publish_connection_invite(
                    &tonk,
                    repo,
                    &subject,
                    &tonk.profile.did(),
                    connection_invite_recovery(&error).0,
                    connection_invite_recovery(&error).1.into(),
                    String::new(),
                )
                .await;
            }
        };
        if super::account::provider(&tonk).await.is_none() {
            let (mode, status) = match super::customer::registration(&tonk).await {
                super::customer::Registration::AwaitingActivation { .. } => {
                    ("activation", "verify your email before inviting an agent")
                }
                super::customer::Registration::Suspended => {
                    ("unavailable", "this account’s sync service is suspended")
                }
                _ => ("account", "create an account or sign in to connect a tool"),
            };
            return publish_connection_invite(
                &tonk,
                repo,
                &subject,
                &expected.root_did,
                mode,
                status.into(),
                String::new(),
            )
            .await;
        }
        let sync_remote = match super::create_invite::resolve_remote_url(&tonk, &repository).await {
            Ok(super::create_invite::RemoteRequirement::Ready(_)) => None,
            Ok(super::create_invite::RemoteRequirement::Refused(reason)) => {
                use super::create_invite::RemoteRefusal;
                let reason = super::create_invite::explain_refusal(&tonk, reason).await;
                if matches!(reason, RemoteRefusal::NotSynced) && fresh {
                    match super::customer::provider_address(&tonk).await {
                        Some(remote) => Some(remote),
                        None => {
                            return publish_connection_invite(
                                &tonk,
                                repo,
                                &subject,
                                &expected.root_did,
                                "account",
                                "sign in to connect this space".into(),
                                String::new(),
                            )
                            .await;
                        }
                    }
                } else {
                    let (mode, status) = connection_remote_recovery(reason);
                    return publish_connection_invite(
                        &tonk,
                        repo,
                        &subject,
                        &expected.root_did,
                        mode,
                        status.into(),
                        String::new(),
                    )
                    .await;
                }
            }
            Err(error) => {
                log!("agent invite remote unavailable: {error}");
                let (mode, status) = connection_invite_recovery(&error);
                return publish_connection_invite(
                    &tonk,
                    repo,
                    &subject,
                    &expected.root_did,
                    mode,
                    status.into(),
                    String::new(),
                )
                .await;
            }
        };
        let issuer = *blake3::hash(&expected.bytes).as_bytes();
        let saved = issued
            .iter()
            .find(|entry| {
                entry.subject == subject
                    && entry.issuer == issuer
                    && entry
                        .state
                        .upgrade()
                        .is_some_and(|state| std::sync::Arc::ptr_eq(&state, env.state()))
            })
            .map(|entry| entry.link);
        if !fresh && let Some(saved) = saved {
            let branch = tonk
                .reactor
                .repository(repo)
                .branch(CONTENT_BRANCH)
                .acquire(&tonk.operator)
                .await
                .map_err(|error| TonkWorkerError::Internal(error.to_string()))?;
            use tonk_schema::domain::agent_handoff::{Account, Status};
            let ready: Vec<tonk_schema::command::AgentHandoffState> = branch
                .state
                .stack()
                .query()
                .select(Query::<tonk_schema::command::AgentHandoffState> {
                    this: Term::from(subject.this()),
                    status: Term::from(Status::from("ready".to_owned())),
                    link: Term::var("link"),
                    account: Term::from(Account::from(expected.root_did.this())),
                })
                .perform(&tonk.operator)
                .try_vec()
                .await
                .map_err(|error| TonkWorkerError::Internal(error.to_string()))?;
            if ready
                .iter()
                .any(|state| *blake3::hash(state.link.0.as_bytes()).as_bytes() == saved)
            {
                return Ok(());
            }
            // The URL was intentionally transient. Losing it must never mint
            // another grant set as a side effect of rendering this panel.
            return publish_connection_invite(
                &tonk,
                repo,
                &subject,
                &expected.root_did,
                "new",
                "invite link is no longer in this session; create a new invite to continue".into(),
                String::new(),
            )
            .await;
        }
        if !fresh {
            match super::agent_connections::has_issued_for_subject(&tonk, &subject).await {
                Ok(false) => {}
                Ok(true) => return publish_connection_invite(
                    &tonk,
                    repo,
                    &subject,
                    &expected.root_did,
                    "new",
                    "an invite was already issued for this space; create a new invite to continue"
                        .into(),
                    String::new(),
                )
                .await,
                Err(error) => {
                    log!("agent invite history unavailable: {error}");
                    return publish_connection_invite(
                        &tonk,
                        repo,
                        &subject,
                        &expected.root_did,
                        "retry",
                        "could not check existing invitations; try again".into(),
                        String::new(),
                    )
                    .await;
                }
            }
        }
        issued.retain(|entry| {
            entry.subject != subject
                || !entry
                    .state
                    .upgrade()
                    .is_some_and(|state| std::sync::Arc::ptr_eq(&state, env.state()))
        });
        publish_connection_invite(
            &tonk,
            repo,
            &subject,
            &expected.root_did,
            "busy",
            "creating agent invitation…".into(),
            String::new(),
        )
        .await?;
        (subject, expected, sync_remote)
    };
    if let Some(remote) = sync_remote {
        let tonk = env.state().write().await;
        let current = match super::identity::local_root(&tonk).await {
            Ok(current) => current,
            Err(error) => {
                log!("agent invite account changed: {error}");
                let (mode, status) = connection_invite_recovery(&error);
                return publish_connection_invite(
                    &tonk,
                    repo,
                    &subject,
                    &tonk.profile.did(),
                    mode,
                    status.into(),
                    String::new(),
                )
                .await;
            }
        };
        if current.bytes != expected.bytes {
            return publish_connection_invite(
                &tonk,
                repo,
                &subject,
                &tonk.profile.did(),
                "retry",
                "account changed; check this space and try again".into(),
                String::new(),
            )
            .await;
        }
        if let Err(error) = enable_sync_for_repository(&tonk, repo, &remote, true).await {
            log!("agent invite sync setup failed: {error}");
            return publish_connection_invite(
                &tonk,
                repo,
                &subject,
                &expected.root_did,
                "retry",
                "could not turn on sync; try again".into(),
                String::new(),
            )
            .await;
        }
    }
    let origin = crate::axum::RequestOrigin::parse(
        &worker_origin().unwrap_or_else(|| "https://tonk.network".into()),
    )
    .map_err(|_| TonkWorkerError::Internal("invalid connection origin".into()))?;
    let minted = super::agent_connections::mint(env.state().clone(), repo.to_owned(), origin).await;
    let minted = match minted {
        Ok(mut response) => {
            response.url = shortened_or_full(response.url).await;
            Ok(response)
        }
        Err(error) => Err(error),
    };
    let tonk = env.state().read().await;
    match minted {
        Ok(response) => {
            let current = match super::identity::local_root(&tonk).await {
                Ok(current) => current,
                Err(error) => {
                    log!("agent invite account changed: {error}");
                    let (mode, status) = connection_invite_recovery(&error);
                    return publish_connection_invite(
                        &tonk,
                        repo,
                        &subject,
                        &tonk.profile.did(),
                        mode,
                        status.into(),
                        String::new(),
                    )
                    .await;
                }
            };
            let current_repository = tonk
                .profile
                .space(repo)
                .load()
                .perform(&tonk.operator)
                .await
                .map_err(|error| TonkWorkerError::Internal(error.to_string()))?;
            if current.root_did != expected.root_did
                || current.bytes != expected.bytes
                || current_repository.did() != subject
                || response.connection.subject != subject.to_string()
            {
                return publish_connection_invite(
                    &tonk,
                    repo,
                    &subject,
                    &tonk.profile.did(),
                    "retry",
                    "account or space changed; check this space and try again".into(),
                    String::new(),
                )
                .await;
            }
            let digest = *blake3::hash(response.url.as_bytes()).as_bytes();
            publish_connection_receipt(&tonk, repo, &subject, &response.connection.id).await?;
            publish_connection_invite(
                &tonk,
                repo,
                &subject,
                &expected.root_did,
                "scoped",
                "ready".into(),
                response.url,
            )
            .await?;
            issued.push(ReadyConnectionInvite {
                state: std::sync::Arc::downgrade(env.state()),
                subject,
                issuer: *blake3::hash(&expected.bytes).as_bytes(),
                link: digest,
            });
            Ok(())
        }
        Err(error) => {
            log!("agent invitation creation failed: {error}");
            let (mode, status) = connection_invite_recovery(&error);
            publish_connection_invite(
                &tonk,
                repo,
                &subject,
                &tonk.profile.did(),
                mode,
                status.into(),
                String::new(),
            )
            .await
        }
    }
}

#[cfg(not(feature = "connection-invites"))]
async fn agent_invitations_unavailable(
    env: &crate::router::CommandEnv,
    repo: &str,
) -> Result<(), TonkWorkerError> {
    let tonk = env.state().read().await;
    let repository = tonk
        .profile
        .space(repo)
        .load()
        .perform(&tonk.operator)
        .await
        .map_err(|error| TonkWorkerError::Internal(error.to_string()))?;
    let subject = repository.did();
    require_real_space(&tonk, &subject).await?;
    publish_agent_handoff(
        &tonk,
        repo,
        &subject,
        &tonk.profile.did(),
        "Tool connections are not enabled on this deployment yet.".into(),
        String::new(),
    )
    .await
}

#[cfg(all(test, not(feature = "connection-invites"), not(target_arch = "wasm32")))]
mod connection_invite_disabled_tests {
    use super::*;
    use tonk_schema::command::NewAgentInvite;

    #[dialog_common::test]
    async fn disabled_build_publishes_an_explicit_refusal_without_a_bearer() {
        let state = crate::router::command::tests::native::test_state().await;
        let repo = create_space_inner(&state, "Disabled tool connection", None)
            .await
            .unwrap();
        let env = crate::router::CommandEnv::new(
            state.clone(),
            crate::router::CommandOrigin {
                repo: repo.clone(),
                branch: CONTENT_BRANCH.into(),
                client: None,
            },
        );

        run_agent_handoff(&env, true, &repo).await.unwrap();

        let tonk = state.read().await;
        let branch = tonk
            .reactor
            .repository(&repo)
            .branch(CONTENT_BRANCH)
            .acquire(&tonk.operator)
            .await
            .unwrap();
        let rows: Vec<tonk_schema::command::AgentHandoffState> = branch
            .state
            .stack()
            .query()
            .select(Query::<tonk_schema::command::AgentHandoffState> {
                this: Term::var("this"),
                status: Term::var("status"),
                link: Term::var("link"),
                account: Term::var("account"),
            })
            .perform(&tonk.operator)
            .try_vec()
            .await
            .unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(
            rows[0].status.0,
            "Tool connections are not enabled on this deployment yet."
        );
        assert!(rows[0].link.0.is_empty());
    }

    /// Through the provider, the disabled build's refusal is the command's
    /// outcome, not a success, even though the handoff ran to completion.
    #[dialog_common::test]
    async fn disabled_build_reports_the_refusal_as_the_outcome() {
        let state = crate::router::command::tests::native::test_state().await;
        let repo = create_space_inner(&state, "Disabled tool connection", None)
            .await
            .unwrap();
        let env = crate::router::CommandEnv::new(
            state.clone(),
            crate::router::CommandOrigin {
                repo: repo.clone(),
                branch: CONTENT_BRANCH.into(),
                client: None,
            },
        );
        let outcome = dialog_capability::Provider::<NewAgentInvite>::execute(
            &env,
            NewAgentInvite {
                this: "cmd:1".parse().unwrap(),
                space: None,
                time: 1.0,
            },
        )
        .await;
        assert!(
            matches!(&outcome, Err(failure) if failure.0.contains("not enabled")),
            "{outcome:?}"
        );
    }

    /// A space's branch cannot ask for a tool connection to another space:
    /// the outcome is the containment refusal, and no handoff state is
    /// published on either space.
    #[dialog_common::test]
    async fn it_refuses_a_handoff_for_another_space() {
        let state = crate::router::command::tests::native::test_state().await;
        let asking = create_space_inner(&state, "Asking", None).await.unwrap();
        let target = create_space_inner(&state, "Target", None).await.unwrap();
        let env = crate::router::CommandEnv::new(
            state.clone(),
            crate::router::CommandOrigin {
                repo: asking.clone(),
                branch: CONTENT_BRANCH.into(),
                client: None,
            },
        );
        let outcome = dialog_capability::Provider::<NewAgentInvite>::execute(
            &env,
            NewAgentInvite {
                this: "cmd:1".parse().unwrap(),
                space: Some(target.parse().unwrap()),
                time: 1.0,
            },
        )
        .await;
        assert!(
            matches!(&outcome, Err(failure) if failure.0.contains("not to another space")),
            "{outcome:?}"
        );

        let tonk = state.read().await;
        for repo in [&asking, &target] {
            let branch = tonk
                .reactor
                .repository(repo)
                .branch(CONTENT_BRANCH)
                .acquire(&tonk.operator)
                .await
                .unwrap();
            let rows: Vec<tonk_schema::command::AgentHandoffState> = branch
                .state
                .stack()
                .query()
                .select(Query::<tonk_schema::command::AgentHandoffState> {
                    this: Term::var("this"),
                    status: Term::var("status"),
                    link: Term::var("link"),
                    account: Term::var("account"),
                })
                .perform(&tonk.operator)
                .try_vec()
                .await
                .unwrap();
            assert!(rows.is_empty(), "a refused handoff must publish nothing");
        }
    }
}

/// Run the `:tonk/enable-sync` command: attach a sync remote to an
/// existing space, then mint an invite when the transient asks for one.
///
/// The share control dispatches this when a user accepts the offer to turn
/// sync on after a refused share. Minting from inside the provider is what
/// makes that a single click: the control needs no completion signal for the
/// attach, because success reaches it as a new invite link on the
/// subscription it already holds — the same path an ordinary mint takes.
///
/// The target is the fact-named space; a content branch naming a
/// DIFFERENT space is refused, and the target must be a real user space
/// — see [`CommandEnv::may_target_space`](crate::router::CommandEnv::may_target_space)
/// and [`require_real_space`].
#[dialog_capability::provider]
impl dialog_capability::Provider<tonk_schema::command::EnableSync> for crate::router::CommandEnv {
    async fn execute(&self, request: tonk_schema::command::EnableSync) -> Outcome {
        execute_enable_sync(self.clone(), request).await
    }
}

async fn execute_enable_sync(
    env: crate::router::CommandEnv,
    request: tonk_schema::command::EnableSync,
) -> Outcome {
    use dialog_corpus::Entity;
    use tonk_schema::prelude::DidExt as _;

    let time = request.time;
    let share = request.share.unwrap_or_default();
    let space = request.space.to_string();
    // An absent remote means "wherever this account syncs" — the
    // page no longer derives an endpoint from its own origin,
    // which it could not even do reliably: a sealed guest's
    // document is `about:srcdoc`, so it had to be told its own
    // origin by the portal bridge first, and a share before that
    // arrived did nothing at all.
    let remote = match given(request.remote) {
        Some(remote) => remote,
        None => {
            let tonk = env.state().read().await;
            match account_sync_remote(&tonk).await {
                Some(remote) => remote,
                None => {
                    log!("EnableSync: no remote given and the account names no provider");
                    return Err(Failure::new(
                        "no sync service was given and this account has none",
                    ));
                }
            }
        }
    };
    let Ok(did) = space.parse::<dialog_varsig::Did>() else {
        log!("EnableSync: '{}' is not a DID", space);
        return Err(Failure::new(format!("{space} is not a space's identity")));
    };
    let key = did.repo_key().to_owned();
    if !env.may_target_space(&key) {
        log!(
            "EnableSync ignored: origin '{}' may not attach a remote to '{}'",
            env.origin().repo,
            key
        );
        return Err(Failure::new(
            "a space can only turn on sync for itself, not another space",
        ));
    }
    {
        // Only a real user space takes a remote from this command —
        // never the profile's own hidden replica or a system repo.
        let tonk = env.state().read().await;
        if let Err(error) = require_real_space(&tonk, &did).await {
            log!("EnableSync '{}' refused: {}", key, error);
            return Err(Failure::new(format!(
                "sync can't be turned on here: {error}"
            )));
        }
    }
    log!("command EnableSync repo={} share={}", key, share);

    if let Err(error) = enable_sync_inner(env.state(), &key, &remote).await {
        log!("EnableSync '{}' failed: {}", key, error);
        if share {
            let subject = match space.parse::<Entity>() {
                Ok(entity) => entity,
                Err(e) => {
                    log!("EnableSync: '{}' is not an entity: {}", space, e);
                    return Err(Failure::new(format!("Could not turn on sync: {error}")));
                }
            };
            publish_share_blocked(
                env.state(),
                &key,
                subject,
                "attach-failed",
                &format!("Could not turn on sync: {error}"),
                time,
            )
            .await;
        }
        return Err(Failure::new(format!("Could not turn on sync: {error}")));
    }

    if !share {
        return Done::with(did.this());
    }
    match run_invite(&env, &key, time).await {
        Ok(RunInvite::Minted(space)) => Done::with(space),
        Ok(RunInvite::Refused(reason)) => Err(Failure::new(format!(
            "Sync is on, but no invite was made: {reason}"
        ))),
        Ok(RunInvite::Attached) => Err(Failure::new("Sync is on, but no invite was made yet")),
        Err(error) => {
            log!("EnableSync '{}': mint after attach failed: {}", key, error);
            Err(Failure::new(format!(
                "Sync is on, but no invite was made: {error}"
            )))
        }
    }
}

/// Generate a membership keypair, delegate `repo_name`'s access to it,
/// assert the public [`Authorization`] on the content branch, and assert
/// the private seed as a [`Credential`] into the reactor's session
/// overlay (so it stays out of replicated storage).
///
/// `time` is the triggering `:tonk/invite` transient's timestamp — unused
/// on the mint path, but threaded through so a refusal (see
/// [`publish_share_blocked`]) can echo the click it answers.
///
/// Split out from the `Invite` provider so the `?` early-return funnels
/// into the single `log!` there, which turns it into the command's outcome.
/// What one pass of [`run_invite`] settled.
enum RunInvite {
    /// Minted an invite for the space, whose subject entity this is.
    Minted(dialog_corpus::Entity),
    /// Refused, with the reason a person can be shown. The share control
    /// has already been told (see [`publish_share_blocked`]).
    Refused(String),
    /// The space had no remote and one was just attached, so a second
    /// pass can now mint. Returned rather than recursing: re-entering
    /// an async fn from inside itself needs boxing for no gain.
    Attached,
}

async fn run_invite(
    env: &crate::router::CommandEnv,
    repo_name: &str,
    time: f64,
) -> Result<RunInvite, TonkWorkerError> {
    use dialog_corpus::Entity;
    use dialog_varsig::Principal as _;
    use tonk_schema::command::{Authorization, Credential};
    use tonk_schema::domain::authorization::{Proof, Remote as AuthorizationRemote};
    use tonk_schema::domain::credential::{Link, Seed};
    use tonk_schema::{Invitation, InvitationExecution};

    let tonk = env.state().read().await.clone();

    let repository = tonk
        .profile
        .space(repo_name)
        .load()
        .perform(&tonk.operator)
        .await
        .map_err(|e| {
            TonkWorkerError::NotFound(format!("Repository '{repo_name}' not found: {e}"))
        })?;
    require_real_space(&tonk, &repository.did()).await?;

    // Both facts are keyed by the repository's *subject* DID — the entity
    // the share view already addresses (`entity={subject}`) — not the
    // membership DID.
    let subject_entity = repository
        .did()
        .to_string()
        .parse::<Entity>()
        .map_err(|e| {
            TonkWorkerError::Internal(format!("repository subject is not a valid entity: {e}"))
        })?;

    if super::account::provider(&tonk).await.is_none() {
        log!("Invite for repo '{}' refused: account required", repo_name);
        drop(tonk);
        publish_share_blocked(
            env.state(),
            repo_name,
            subject_entity,
            tonk_worker_api::share::BLOCKED_ACCOUNT_REQUIRED,
            "Create an account or log in before sharing this space.",
            time,
        )
        .await;
        return Ok(RunInvite::Refused(
            "Create an account or log in before sharing this space.".into(),
        ));
    }

    // Resolve the sync endpoint BEFORE minting anything. An invite with no
    // remote lands its recipient in a space that can never fill, so there is
    // nothing worth generating key material for. Refusing here also means a
    // refusal costs no delegation and rotates no credential.
    let remote_execution = match super::create_invite::resolve_remote_url(&tonk, &repository)
        .await?
    {
        super::create_invite::RemoteRequirement::Ready(execution) => execution,
        super::create_invite::RemoteRequirement::Refused(reason) => {
            // Say WHY there is no remote. "Attach one" is the right
            // offer only when a provider exists to attach to.
            let reason = super::create_invite::explain_refusal(&tonk, reason).await;
            log!("Invite for repo '{}' refused: {}", repo_name, reason.code());
            let subject = repository.did().to_string();
            drop(tonk);

            // Whether to issue a link or get an account first is the
            // worker's call, not the caller's. A share that needs an
            // account is not a failure the control should interpret
            // and repair — it is this handler's next step, so it
            // asks for the account itself and the share resumes when
            // the account facts land.
            //
            // Not awaited: registration may take a ceremony, an
            // email round trip, or never finish, and a handler held
            // open across that is held open forever.
            if reason.code() == tonk_worker_api::share::BLOCKED_NEEDS_ACCOUNT
                && let Some(client) = env.client()
                && let Err(error) = super::navigate::request_account_link(client, &subject).await
            {
                log!("Invite: could not ask the page to add an account: {error}");
            }

            // `not-synced` is not a refusal either: the account has a
            // provider, this space simply has no remote yet, and
            // attaching one is this handler's next step rather than a
            // question for the caller. Sharing a local-only space is
            // exactly the moment it earns its remote.
            //
            // Without this the click had nowhere to go. The control's
            // own prompt for this case was removed when the worker took
            // the decision over, so the share refused, nothing attached,
            // and the button span until it timed out.
            if reason.code() == tonk_worker_api::share::BLOCKED_NOT_SYNCED {
                let provider = {
                    let tonk = env.state().read().await;
                    super::customer::provider_address(&tonk).await
                };
                match provider {
                    Some(remote) => {
                        log!("Invite for repo '{repo_name}': attaching {remote} before minting");
                        match enable_sync_inner(env.state(), repo_name, &remote).await {
                            // Attached. Report it and let the caller mint:
                            // re-entering `run_invite` here would be async
                            // recursion, which needs boxing for no gain.
                            Ok(()) => return Ok(RunInvite::Attached),
                            Err(error) => {
                                log!("Invite for repo '{repo_name}': attach failed: {error}")
                            }
                        }
                    }
                    None => log!("Invite for repo '{repo_name}': the account names no provider"),
                }
            }

            publish_share_blocked(
                env.state(),
                repo_name,
                subject_entity,
                reason.code(),
                reason.detail(),
                time,
            )
            .await;
            return Ok(RunInvite::Refused(reason.detail().to_string()));
        }
    };

    // A share is a promise the recipient can actually pull, and an
    // upstream can outlive its provisioning (a space created before the
    // account had an active customer keeps its remote while the service
    // refuses every presign). Whether the consumer row exists is read
    // from the account db first: the `SpaceProvider` fact is written
    // when `/provider/add` succeeds and retracted when the gate stops
    // serving the subject, so a provisioned space mints its link with
    // no registration call at all. Only a space with no record runs the
    // ceremony for owned authority — a legacy space provisioned before the
    // fact existed, or one whose earlier attempt failed. Joined authority
    // keeps its existing provider; this account need not have its record.
    // Success for an owned space records the fact,
    // so it runs once, not per share. Best effort like the enable-sync
    // attach: a foreign remote (self-hosted, a test server) is not our
    // access service, and refusing the mint over it would make those
    // unshareable.
    let own_service = remote_is_own_service(&tonk, remote_execution.access_url.as_str()).await;
    match if super::customer::space_provider_recorded(&tonk, &repository.did()).await {
        Ok(())
    } else {
        provision_space_consumer(&tonk, &repository.did()).await
    } {
        Ok(()) => {}
        // Our own service said no, and waiting will not change the
        // answer. A link minted anyway points at a space the service
        // will not serve — the recipient meets "you don't have this
        // space" — so the share is refused with the reason instead.
        Err(error @ TonkWorkerError::Upstream { .. })
            if own_service && !super::customer::is_retryable(&error) =>
        {
            log!("Invite for repo '{repo_name}': the service refused to provision: {error}");
            drop(tonk);
            publish_share_blocked(
                env.state(),
                repo_name,
                subject_entity,
                tonk_worker_api::share::BLOCKED_NOT_PROVISIONED,
                &error.to_string(),
                time,
            )
            .await;
            return Ok(RunInvite::Refused(format!(
                "The sync service would not serve this space: {error}"
            )));
        }
        Err(error) => {
            log!("Invite for repo '{repo_name}': provisioning skipped: {error}");
        }
    }

    // The endpoint rides inside the signed chain (`home.address` meta), so
    // the URL carries no `&remote=` suffix any more. The suffix slot stays
    // empty rather than removed: `:tonk/authorization.remote` is a required
    // field of the seeded concept, and the URL assembler treats an empty
    // suffix as absent.
    let remote = String::new();

    // Mint a fresh membership keypair. Its private seed becomes the invite
    // URL's `#` fragment; its public DID is the audience the repo access is
    // delegated to. The browser never sees this DID.
    let (signer, seed_bytes) = super::create_invite::generate_ephemeral().await?;
    let membership_did = signer.did();
    let seed = bs58::encode(seed_bytes).into_string();

    // The leaf is signed with the space's upstream in its `home.address`
    // meta and — when one has hydrated here — its display name in
    // `space.name`, so both ride inside the signed grant: the endpoint
    // because the grant and the address must not be swappable
    // independently, the name as the invitation's historical fact ("you
    // were invited to a space called X", true after any rename).
    let mut meta = tonk_invite::home_address_meta(&remote_execution.access_url);
    if let Some(name) = repository_display_name(&tonk, &repository, repo_name).await {
        meta.extend(tonk_invite::space_name_meta(&name));
    }
    let delegation: dialog_ucan::UcanDelegation = tonk
        .profile
        .access()
        .claim(Subject::from(repository.did()).attenuate(Use))
        .delegate(membership_did)
        .meta(meta)
        .perform(&tonk.operator)
        .await
        .map_err(|e| TonkWorkerError::Internal(format!("failed to create delegation: {e}")))?;
    let chain = delegation.into_chain();

    // Derive the invitation record from the chain as minted — before it's
    // serialized away — so the meta-branch roster carries this invite. The
    // claim side self-heals a missing record, but the mint should write its
    // own. Guaranteed `Some`: the delegation is scoped to the repo subject.
    let invitation =
        Invitation::from_chain(&chain).expect("invite delegation is scoped to a specific subject");
    let execution = InvitationExecution::new(&invitation, "open");

    // base58-encode the delegation chain — the `?access=` parameter the
    // view reads back and assembles into the final URL.
    let chain_bytes = chain.to_bytes().map_err(|e| {
        TonkWorkerError::Internal(format!("failed to serialize delegation chain: {e}"))
    })?;
    let proof = bs58::encode(&chain_bytes).into_string();

    // Assemble the invite URL the recipient opens. Built here rather than
    // concatenated in the view template so there is exactly one definition
    // of an invite URL, and so it can be shortened — an async round-trip a
    // template can't make. The display name needs no URL carrier: it
    // rides in the chain's signed `space.name` meta, inside `access=`.
    //
    // The grant waits in the space as the membership key's ticket, and the
    // link names only the space and the key's seed; the recipient claims
    // the ticket with that key. When the space's service does not keep the
    // ticket, the link carries the chain in `access=` instead, which
    // redeems the same way (see `issue_ticket`).
    let link = match super::create_invite::issue_ticket(
        &tonk,
        &remote_execution.access_url,
        &chain,
        seed_bytes,
    )
    .await
    {
        Some(link) => with_referral(link, repo_name),
        None => {
            invite_url(
                &proof,
                &remote,
                &seed,
                repo_name,
                &remote_execution.access_url,
            )
            .await?
        }
    };

    // Attempt the shortcut HERE, before the credential overlay and the
    // share control's row are written. Both are read for the first url
    // they carry, and that url is what reaches the clipboard — a shorter
    // one published afterwards arrives too late to be copied.
    //
    // Outside the state lock, which guards the whole worker (profile,
    // operator, and the reactor's cached handles and subscriptions).
    // Holding it across a network round-trip would stall every reader,
    // not just a writer: the lock is write-preferring, so one queued
    // writer parks every reader behind it. Nothing below the drop
    // borrows from the guard — the rest of the mint reaches state
    // through `tonk.reactor` and `tonk.operator`, both re-resolved from
    // the guard taken back afterwards, which also means this picks up a
    // session rotated while the shortcut was in flight rather than
    // committing under a retired operator.
    //
    // Best effort, as the shortcut always was: a `PUT /@` that fails,
    // answers non-conformingly, or stops answering at all (each leg
    // carries its own timeout) leaves the long URL standing, which is
    // fully functional. Minting never fails, or hangs, because a
    // convenience did.
    drop(tonk);
    let link = shortened_or_full(link).await;
    let tonk = env.state().read().await;

    let authorization = Authorization {
        this: subject_entity.clone(),
        proof: Proof(proof),
        remote: AuthorizationRemote(remote),
    };

    // Write the private seed and the assembled URL into the session overlay
    // and schedule a poll of this branch so the change propagates even
    // though it never commits durably. Neither reaches replicated storage:
    // the URL carries the seed in its `#` fragment, so it is exactly as
    // secret as the seed and lives on the same overlay-only concept.
    // `Credential` is cardinality-one keyed on the subject, so asserting
    // supersedes any prior credential in place — no whole-overlay clear,
    // which would also drop the tab's `:tonk/site` fact and collapse the
    // share view to "not found".
    tonk.reactor
        .repository(repo_name)
        .branch(CONTENT_BRANCH)
        .overlay()
        .assert(Credential {
            this: subject_entity.clone(),
            seed: Seed(seed),
            link: Link(link.clone()),
        })
        .write()
        .perform(&tonk.operator)
        .await
        .map_err(|e| {
            TonkWorkerError::Internal(format!("failed to write credential overlay: {e}"))
        })?;

    // The same answer in the shape the share control subscribes to, on
    // PROFILE main rather than the space: one row per space whose
    // `status` says where the invite has got to, carrying the url once
    // there is one. `Credential` above keeps the seed beside it on the
    // space for readers that need both; this is what a view renders.
    //
    // On profile main because the Hub renders one share control per row,
    // and a control subscribed to the space made merely LISTING spaces
    // query into each one — which mounts it (`query.rs` adopts on first
    // use), so opening the Hub replicated the whole account. The state is
    // this device's view of a click it made; nothing about it needs the
    // space's branch. See `plan/share-intent.md`.
    publish_share_fact(
        &tonk,
        tonk_schema::command::InviteState::granted(subject_entity, link.clone()),
    )
    .await;

    // Ensure the self-identity overlay (`state:self`) is present so the
    // topbar identity chip renders. The overlay builder above no longer
    // clears the whole overlay (which previously wiped `state:self` and the
    // tab's `:tonk/site`), so this is a guarantee, not a recovery: if no
    // sync-status poll has stamped it yet, this fills it in.
    crate::router::sync::publish_self_identity(&tonk, repo_name, CONTENT_BRANCH).await;

    // Assert the public authorization durably — committed **through the
    // reactor** so its cached branch sees the fact. The commit schedules
    // its own poll on the same branch; the dispatcher's drain coalesces it
    // with the overlay write above into a single re-evaluation that fans
    // the now-complete invitation out to the share view.
    tonk.reactor
        .repository(repo_name)
        .branch(CONTENT_BRANCH)
        .transaction()
        .assert(authorization)
        .commit()
        .perform(&tonk.operator)
        .await
        .map_err(|e| {
            TonkWorkerError::Internal(format!("failed to commit authorization fact: {e}"))
        })?;

    // Record the invitation on the repo's content branch — the durable
    // roster half of the invite (the URL with its secret fragment is never
    // stored). Mirrors the HTTP `create_invite` route so both mint paths
    // leave the same roster fact for the claim side to match against, and
    // routes through the *reactor's* cached handle for the same reason the
    // `Authorization` commit above does: a commit on a separately-opened
    // handle would leave the cached one pinned at a stale head.
    tonk.reactor
        .repository(repo_name)
        .branch(CONTENT_BRANCH)
        .transaction()
        .assert(invitation)
        .assert(execution)
        .commit()
        .perform(&tonk.operator)
        .await
        .map_err(|e| TonkWorkerError::Internal(format!("failed to record invitation: {e}")))?;

    super::create_invite::retain_invite_authority(&tonk, repo_name, &chain).await?;

    crate::router::navigate::notify_analytics(
        env.client(),
        tonk_worker_api::AnalyticsEvent::SpaceShared {
            space: repo_name.to_owned(),
        },
    );
    log!("Minted invitation for repo '{}'", repo_name);

    // The mint is complete and the link it carries is final — already
    // shortened, or the long URL a failed shortcut fell back to. Fan it
    // out; there is no second, better url coming, so the control settles
    // its clipboard write on this one.
    tonk.reactor.run_scheduled_polls(&tonk.operator).await;

    Ok(RunInvite::Minted(repository.did().this()))
}

/// Record why a share click could not mint, on the space's content-branch
/// session overlay, keyed by the subject.
///
/// Overlay-only, exactly like the `Credential` a successful mint writes: a
/// refusal is this device's answer to this click, not a property of the space,
/// and it must never replicate. The write schedules a poll, so the dispatcher's
/// drain fans it out to the share control's subscription in the same pass as a
/// successful mint would have been.
///
/// `time` echoes the refused command's timestamp. The fact is cardinality-one
/// on the subject, so it lingers and replays on every resubscribe; the echo is
/// what lets the control tell this refusal from a replay of an older one, which
/// is why the fact never needs retracting.
/// The `invite:*` status a refusal code becomes.
///
/// Pinned by `it_keeps_a_repairable_refusal_open`.
///
/// Only reasons nothing can repair are terminal. `not-synced` and
/// `needs-account` are answered by attaching a remote or making an
/// account, so the request stays open rather than reporting a failure
/// the user is in the middle of fixing.
fn invite_status_for(code: &str) -> &'static str {
    use tonk_schema::command::InviteState;
    use tonk_worker_api::share;
    match code {
        share::BLOCKED_SUSPENDED => InviteState::SUSPENDED,
        share::BLOCKED_UNSHAREABLE_REMOTE => InviteState::UNSHAREABLE,
        // Repairable, or an attach that can be retried.
        _ => InviteState::REQUESTED,
    }
}

async fn publish_share_blocked<'a>(
    state: &'a AppState,
    repo_name: &'a str,
    subject: dialog_corpus::Entity,
    code: &'a str,
    detail: &'a str,
    time: f64,
) {
    use tonk_schema::command::ShareBlocked;
    use tonk_schema::domain::share;

    let blocked = ShareBlocked {
        this: subject.clone(),
        blocked: share::Blocked(code.to_owned()),
        detail: share::Detail(detail.to_owned()),
        time: share::Time(time),
    };
    let tonk = state.read().await;
    if let Err(error) = tonk
        .reactor
        .repository(repo_name)
        .branch(CONTENT_BRANCH)
        .overlay()
        .assert(blocked.clone())
        .write()
        .perform(&tonk.operator)
        .await
    {
        log!("failed to publish share refusal for '{repo_name}': {error}");
    }

    // The share control reads profile main, not the space: every
    // subscription on one element shares the element's routing
    // context, and the control's is profile main (see `PROFILE_WITH`
    // in tonk-fab's share). A refusal only on the space never reached
    // it, so every refused click waited out the control's timeout.
    publish_share_fact(&tonk, blocked).await;

    // The same refusal in the shape the share control subscribes to, on
    // profile main for the reason the grant is. Only a terminal reason
    // becomes a terminal status: a refusal the user can repair (no
    // account yet, no remote yet) leaves the request open, because the
    // click has not finished failing — it is waiting on something.
    publish_share_fact(
        &tonk,
        tonk_schema::command::InviteState::denied(subject, invite_status_for(code)),
    )
    .await;
}

/// Publish the share control's view of an invite (its state, or the
/// refusal that ends it) onto PROFILE main's overlay, keyed on the
/// space's subject.
///
/// Overlay because the url carries the membership seed in its fragment
/// and must not reach storage, and because the row is a per-session view
/// of one click rather than a durable record — the durable record of a
/// minted invite is `Invitation`, on the space.
async fn publish_share_fact<S: dialog_corpus::Statement>(tonk: &TonkState, fact: S) {
    let main = match tonk
        .reactor
        .profile_repository()
        .branch(&tonk.active_branch)
        .acquire(&tonk.operator)
        .await
    {
        Ok(main) => main,
        Err(error) => {
            log!("invite state: open profile main: {error}");
            return;
        }
    };
    main.state.assert_overlay(fact);
    tonk.reactor
        .schedule_poll(std::sync::Arc::clone(&main.state));
    tonk.reactor.run_scheduled_polls(&tonk.operator).await;
}

/// The shortcut for `link`, or `link` itself when there isn't one.
///
/// Every way the attempt can end badly resolves to the full URL: an
/// unreachable or unresolvable host, a request that times out, a non-2xx
/// (a target over the service's size cap answers 400), a 200 carrying
/// anything but the target's own content address, and a stored shortcut
/// whose probe serves bytes instead of redirecting or redirects somewhere
/// else. All of them mean the host does not provide shortening, and the
/// long URL is fully functional, so none of them may fail a mint.
///
/// Named rather than inlined so the fallback is reachable from a test
/// without standing up a misbehaving shortcut host.
async fn shortened_or_full(link: String) -> String {
    match super::create_invite::shorten(&link).await {
        Ok(short) => short,
        Err(error) => {
            log!("invite shortcut failed; using the full URL: {error}");
            link
        }
    }
}

/// Assemble the long invite URL a recipient opens.
///
/// The long form is
/// `{origin}/join?access={proof}{remote}&tonk_channel=reshare&tonk_space={hash}#{seed}`.
/// `remote` is the legacy ready-to-append `&remote=…` suffix and is empty when
/// the signed delegation carries the endpoint itself. The share pipeline has
/// already refused a space with no usable remote. This is the shape the share
/// view used to concatenate from three overlay fields; building it here gives
/// it one definition and lets it be shortened.
///
/// Shortening is not done here — it is a network round-trip, and this
/// runs while the URL is still being assembled. [`run_invite`] attempts it
/// on the result, before the link is written anywhere, and falls back to
/// this long form when the shortcut service does not answer.
async fn invite_url(
    proof: &str,
    remote: &str,
    seed: &str,
    space_key: &str,
    access_url: &Url,
) -> Result<String, TonkWorkerError> {
    // The link lives on the host serving the SPACE — the origin derived
    // from its access endpoint (the same derivation the CLI uses) — not
    // on whatever surface happened to mint it. That host is where the
    // space's members already sync, and it is the origin whose
    // same-origin shortcut store can answer the short link's relative
    // redirect. There is no fallback base: `run_invite` has already
    // refused a space without a usable remote (that is what the share
    // bar's login/attach prompts are), so an endpoint that yields no
    // origin here is a bug worth failing on, not a case to paper over
    // with a link rooted somewhere the space is not served.
    //
    // No network here: this only assembles. `run_invite` attempts the
    // shortcut on the result, before the link reaches the overlay or the
    // share control's row, so what it delivers is already final.
    let base = tonk_invite::base_url_for_remote(access_url.as_str()).map_err(|error| {
        TonkWorkerError::Internal(format!(
            "the space's access endpoint yields no invite base: {error:#}"
        ))
    })?;
    Ok(long_invite_url(&base, proof, remote, seed, space_key))
}

/// The service worker's own origin, or `None` outside a worker scope.
///
/// No longer part of the invite base — a minted link lives on the host
/// serving the space, not the surface that minted it (see [`invite_url`])
/// — but still what worker-relative endpoints (`/api/…` calls the worker
/// makes to its own deployment) resolve against.
pub(super) fn worker_origin() -> Option<String> {
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    {
        crate::cache::scope_origin()
    }
    // A native host serves no origin of its own; the access-service
    // address must come from recorded facts (an account provider) or
    // host configuration, so "derive it from where I am serving" has no
    // native answer. Callers already treat `None` as "the service is
    // unknown" and refuse or degrade visibly.
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    {
        None
    }
}

/// Assemble the long (un-shortened) invite URL.
///
/// `base` is the resolved `…/join` base on the host serving the space —
/// required, because a space with no serving host was refused before the
/// mint ever got here (see [`invite_url`]). The URL then receives an
/// organic channel and hashed space token before being returned.
///
/// `remote` is already a ready-to-append `&remote=…` suffix and is empty for a
/// modern delegation whose signed metadata names the shareable remote (see
/// `RemoteRefusal`). The seed is the fragment and never the query: it must not
/// reach a server, and the shortcut service is handed only the path + query.
///
/// The space's display name needs no slot here: it rides in the chain's
/// signed `space.name` meta, inside the `access=` parameter itself.
fn long_invite_url(base: &str, proof: &str, remote: &str, seed: &str, space_key: &str) -> String {
    with_referral(format!("{base}?access={proof}{remote}#{seed}"), space_key)
}

/// Add the referral attribution a shared link carries: the organic
/// channel and the hashed space token.
fn with_referral(link: String, space_key: &str) -> String {
    match tonk_analytics::launch::space_referral_url(&link, space_key) {
        Ok(url) => url,
        Err(error) => {
            // Referral metadata must never turn a valid authority grant into
            // a failed share. The link is still a complete invite.
            log!("invite: could not add referral attribution: {error}");
            link
        }
    }
}

/// Run the [`PauseSync`] command.
///
/// Toggles auto-sync for the space the command NAMES: reads the durable
/// [`ReplicaSyncEnabled`] preference at the `state:here` singleton, flips it
/// (`active` ⇄ `paused`, defaulting an absent fact to "pause"), and commits the
/// new value on that space's content branch. On pause it stamps `sync:paused`
/// into the live-status overlay so the chip and banner update at once; on
/// resume it leaves the overlay for the next status sweep (which resumes now
/// that the gate is open).
///
/// The preference lives on the space's content branch — not the profile meta —
/// so the sealed-guest chip can read it (it can only reach the branch the
/// `<tonk-portal>` is mounted under) and so the service worker's background
/// sweep can gate on it (the same branch it syncs). Keyed on `state:here`, the
/// same singleton the live status uses, so both fold into one chip
/// subscription.
///
/// Naming the target is what lets the FAB dispatch this from the profile
/// branch; a content branch naming a DIFFERENT space is refused — see
/// [`CommandEnv::may_target_space`](crate::router::CommandEnv::may_target_space).
///
/// [`PauseSync`]: tonk_schema::command::PauseSync
/// [`ReplicaSyncEnabled`]: tonk_schema::ReplicaSyncEnabled
#[dialog_capability::provider]
impl dialog_capability::Provider<tonk_schema::command::PauseSync> for crate::router::CommandEnv {
    async fn execute(&self, command: tonk_schema::command::PauseSync) -> Outcome {
        use tonk_schema::prelude::DidExt as _;

        // The repo key is the space DID's suffix; a space's content
        // branch is always `main`.
        let Some(repo) = command
            .space
            .to_string()
            .parse::<dialog_varsig::Did>()
            .ok()
            .map(|did| did.repo_key().to_owned())
        else {
            log!("PauseSync: no/unparseable target space, skipping");
            return Err(Failure::new("the space to pause is not a space's identity"));
        };
        if !self.may_target_space(&repo) {
            log!(
                "PauseSync ignored: origin '{}' may not toggle sync for '{}'",
                self.origin().repo,
                repo
            );
            return Err(Failure::new(
                "a space can only pause its own sync, not another space's",
            ));
        }
        let branch = CONTENT_BRANCH.to_string();
        log!("command PauseSync repo={} branch={}", repo, branch);

        if let Err(error) = run_pause_sync(self, &repo, &branch).await {
            log!("PauseSync for repo '{}' failed: {}", repo, error);
            return Err(Failure::new(format!(
                "couldn't change whether the space syncs: {error}"
            )));
        }
        Done::with(command.space)
    }
}

/// Run the [`ProfileRename`] command.
///
/// Fired when the topbar identity chip's `<inline-editable>` commits a
/// transient [`ProfileRename`]. It persists the new display name as a
/// durable [`ProfileName`] override on the profile's meta branch, then
/// re-stamps the self member's [`MemberName`] on every space the profile
/// belongs to so all of its rosters reflect the new name at once.
///
/// The new name is the only payload; the spaces to re-stamp come from
/// the profile's replica index on the meta branch. The target is always
/// THE PROFILE — never a space named by a field or the origin — so no
/// origin constraint applies. An empty/whitespace name is a no-op — a
/// member can't blank their own name out.
///
/// [`ProfileRename`]: tonk_schema::command::ProfileRename
/// [`ProfileName`]: tonk_schema::ProfileName
/// [`MemberName`]: tonk_schema::MemberName
#[dialog_capability::provider]
impl dialog_capability::Provider<tonk_schema::command::ProfileRename>
    for crate::router::CommandEnv
{
    async fn execute(&self, command: tonk_schema::command::ProfileRename) -> Outcome {
        let name = command.name;
        let name = name.trim();
        // Don't let a member blank their own name out. Nothing was saved,
        // so the outcome is a refusal rather than a quiet success.
        if name.is_empty() {
            return Err(Failure::new("a display name can't be blank"));
        }
        let key = self.origin().repo.clone();
        log!("command ProfileRename repo={} name={}", key, name);

        let (status, detail) = match run_profile_rename(self, name).await {
            Ok(()) => ("renamed", "Display name saved."),
            Err(error) => {
                log!("ProfileRename for repo '{}' failed: {}", key, error);
                ("failed", profile_rename_failure_detail(&error))
            }
        };
        report_profile_rename(self.state(), &command.this, status, detail).await;
        if status == "failed" {
            return Err(Failure::new(detail));
        }
        let profile = self.state().read().await.profile.did().this();
        Done::with(profile)
    }
}

/// What the name chip tells the user when a [`ProfileRename`] fails.
///
/// A linked account whose state is not ready yet (most often an email that
/// has not been verified) refuses the rename; retrying cannot help, so say
/// what will. Any other failure keeps the generic retry hint, since its
/// message is a diagnostic rather than something to show.
///
/// [`ProfileRename`]: tonk_schema::command::ProfileRename
pub(crate) fn profile_rename_failure_detail(error: &TonkWorkerError) -> &'static str {
    match error {
        TonkWorkerError::AccountStateUnavailable(_) => {
            "Please verify your email using the verification link we sent before changing your display name."
        }
        _ => "Couldn't save your display name. Try again.",
    }
}

/// Persist the display-name override on the profile meta branch and
/// re-stamp `MemberName` on every space's content branch.
///
/// Split out from the `ProfileRename` provider so the `?` early-return
/// funnels into the single `log!` there, which turns it into the
/// command's outcome.
async fn run_profile_rename(
    env: &crate::router::CommandEnv,
    name: &str,
) -> Result<(), TonkWorkerError> {
    let tonk = env.state().read().await.clone();
    crate::router::account_state::rename_display_name(&tonk, name).await?;

    // Prompt an immediate push so peers see the new name without waiting for
    // the heartbeat. Linked and unlinked paths both queue their durable writes
    // before this compatibility notification.
    drop(tonk);
    crate::router::join::notify_sync(env.client());
    Ok(())
}

/// Outcome of a rename, surfaced rather than swallowed.
///
/// `PauseSyncHandler` logs and returns on a missing replica. Rename must not:
/// a silently-dropped rename looks successful to the user, which is the
/// failure class this whole design attacks.
///
/// Compiled for the wasm handler that uses it and for native tests (see
/// [`rename_outcome`]) — never for a plain native build, where it would sit
/// unused and trip the `-D warnings` dead-code lint.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum RenameOutcome {
    /// The rename committed.
    Renamed,
    /// The rename did not commit; the caller must not treat this as success.
    Failed,
}

/// Map a rename result to an outcome the chip can reflect.
///
/// Pure and native-testable — the handler around it is wasm-gated, so this is
/// the seam where the "do not swallow a failed rename" decision is pinned.
/// Any error is `Failed`: `RepositoryError` carries no `NotFound` variant, so
/// an absent replica arrives as `Internal` from the acquire, and the chip's
/// response is the same either way — revert, do not show a phantom success.
pub(crate) fn rename_outcome(result: Result<(), RepositoryError>) -> RenameOutcome {
    match result {
        Ok(()) => RenameOutcome::Renamed,
        Err(_) => RenameOutcome::Failed,
    }
}

/// Run the [`RenameRepository`] command.
///
/// The space-side `tonk/rename-repository` rule (`core.clj`) binds the
/// command's `subject` to `?this` and asserts the new name directly — but
/// that rule lives on the space's OWN branch, so it can never see a claim
/// dispatched from the profile branch. This provider is the worker-side
/// replacement: it reads the target `space` off the command (like
/// [`PauseSync`](tonk_schema::command::PauseSync)) rather than the dispatch
/// origin, so the FAB's name chip can dispatch from the profile branch with
/// nothing seeded per-space. A content branch naming a DIFFERENT space is
/// refused, and the target must be a real user space — see
/// [`CommandEnv::may_target_space`](crate::router::CommandEnv::may_target_space)
/// and [`require_real_space`].
///
/// [`RenameRepository`]: tonk_schema::command::RenameRepository
#[dialog_capability::provider]
impl dialog_capability::Provider<tonk_schema::command::RenameRepository>
    for crate::router::CommandEnv
{
    async fn execute(&self, command: tonk_schema::command::RenameRepository) -> Outcome {
        use tonk_schema::prelude::DidExt as _;

        const REFUSED: &str = "This space can't be renamed from here.";

        let Ok(did) = command.space.to_string().parse::<dialog_varsig::Did>() else {
            log!("RenameRepository: unparseable target space, skipping");
            report_repository_rename(self.state(), &command.this, "failed", REFUSED).await;
            return Err(Failure::new(
                "the space to rename is not a space's identity",
            ));
        };
        // `repo_key()` is the FULL DID, not a suffix.
        let repo = did.repo_key().to_owned();
        if !self.may_target_space(&repo) {
            log!(
                "RenameRepository ignored: origin '{}' may not rename '{}'",
                self.origin().repo,
                repo
            );
            report_repository_rename(self.state(), &command.this, "failed", REFUSED).await;
            return Err(Failure::new(
                "a space can only rename itself, not another space",
            ));
        }
        {
            // Only a real user space is renameable from this command —
            // never the profile's own hidden replica or a system repo.
            let tonk = self.state().read().await;
            if let Err(error) = require_real_space(&tonk, &did).await {
                log!("RenameRepository '{}' refused: {}", repo, error);
                drop(tonk);
                report_repository_rename(self.state(), &command.this, "failed", REFUSED).await;
                return Err(Failure::new(format!(
                    "this space can't be renamed: {error}"
                )));
            }
        }
        log!("command RenameRepository repo={}", repo);

        let result = run_rename_repository(self, &repo, &command.name).await;
        let failure_detail = result.as_ref().err().map(ToString::to_string);
        if rename_outcome(result) == RenameOutcome::Failed {
            let detail = failure_detail.unwrap_or_default();
            log!("RenameRepository for repo '{}' failed: {}", repo, detail);
            report_repository_rename(
                self.state(),
                &command.this,
                "failed",
                "Couldn't rename this space. Try again.",
            )
            .await;
            return Err(Failure::new(format!("couldn't rename the space: {detail}")));
        }
        report_repository_rename(self.state(), &command.this, "renamed", "Space renamed.").await;
        Done::with(did.this())
    }
}

/// Assert the repository's own [`RepositoryName`] on its content branch,
/// keyed by the subject DID — the same fact the space-side
/// `tonk/rename-repository` rule used to write. Split out from
/// [`RenameRepositoryHandler::run`] so the caller funnels every failure
/// through [`rename_outcome`] rather than a bare `?`.
async fn run_rename_repository(
    env: &crate::router::CommandEnv,
    repo: &str,
    name: &str,
) -> Result<(), RepositoryError> {
    use tonk_schema::prelude::DidExt as _;

    let tonk = env.state().read().await;

    // The durable key: the repository's own subject DID, read straight off
    // the branch handle rather than re-parsed from `repo` (they're the same
    // DID either way).
    let session = tonk
        .reactor
        .repository(repo)
        .branch(CONTENT_BRANCH)
        .acquire(&tonk.operator)
        .await
        .map_err(|e| {
            RepositoryError::Internal(format!("{repo}/{CONTENT_BRANCH} not found: {e}"))
        })?;
    let subject = session.handle().of().this();

    log!("RenameRepository repo={} name={}", repo, name);

    // Commit the new name through the reactor so subscriptions re-poll. `name`
    // is cardinality-one, so the assert supersedes the prior value — the same
    // fact the standard-library rule wrote.
    tonk.reactor
        .repository(repo)
        .branch(CONTENT_BRANCH)
        .transaction()
        .assert(RepositoryName {
            this: subject,
            name: tonk_schema::domain::repo::Name(name.to_string()),
        })
        .commit()
        .perform(&tonk.operator)
        .await
        .map_err(|e| RepositoryError::Internal(format!("failed to commit repository name: {e}")))?;

    tonk.reactor.run_scheduled_polls(&tonk.operator).await;
    // Mirror the new name into the account directory so devices that
    // have not replicated this space still label it correctly.
    if let Ok(subject) = repo.parse::<Did>()
        && let Err(error) = tonk
            .reactor
            .profile_repository()
            .branch(&tonk.active_branch)
            .transaction()
            .assert(tonk_schema::SpaceName::new(&subject, name))
            .commit()
            .perform(&tonk.operator)
            .await
    {
        log!("RenameRepository directory mirror skipped: {error}");
    }
    Ok(())
}

/// Run the [`RemoveSpace`] command: the user confirmed a Hub row's
/// delete overlay. Removal is device-local and ordered so the visible
/// state commits first and cleanup is best-effort behind it — see
/// [`remove_space_inner`].
///
/// Execution refuses any transient whose origin repo is non-empty. This
/// is the first *destructive* command reachable through shape-matched
/// cross-branch dispatch: `dom.event.current-target.dataset/remove` is
/// just an attribute name, so the same-shaped fact committed on ANY
/// content branch — a joined space's own notation, or a same-origin
/// POST to that repo's `/transact` — would otherwise let it name and
/// delete any space by DID, regardless of where the command actually
/// fired. The Hub's delete form commits on the profile branch, whose
/// origin `repo` is always empty (`transact_profile` in `transact.rs`
/// never names a repo — the same reasoning `transact_profile`'s
/// sealed-guest check relies on), so refusing a non-empty origin is
/// exactly "only the Hub can fire this."
///
/// [`RemoveSpace`]: tonk_schema::command::RemoveSpace
#[dialog_capability::provider]
impl dialog_capability::Provider<tonk_schema::command::RemoveSpace> for crate::router::CommandEnv {
    async fn execute(&self, command: tonk_schema::command::RemoveSpace) -> Outcome {
        let receipt = command.this;
        let subject = command.subject;
        // See the doc above: only the profile branch (empty origin
        // repo) may fire this. A non-empty origin means the fact came
        // from a content branch — matched by shape, not by who asked —
        // so it is ignored rather than trusted to remove anything.
        if !self.origin().repo.is_empty() {
            log!(
                "RemoveSpace ignored: origin '{}' is not the profile branch",
                self.origin().repo
            );
            return Err(Failure::new(
                "spaces can only be removed from the profile, not from inside a space",
            ));
        }
        log!("command RemoveSpace subject={}", subject);
        let subject: Did = match subject.to_string().parse() {
            Ok(did) => did,
            Err(error) => {
                log!("RemoveSpace: '{}' is not a DID: {}", subject, error);
                report_space_removal(
                    self.state(),
                    &receipt,
                    "failed",
                    "Invalid space identifier.",
                )
                .await;
                return Err(Failure::new("Invalid space identifier."));
            }
        };
        // A space this account PROVIDES has a copy on Tonk services,
        // and dropping the local replica alone would strand it there.
        //
        // `space_provider_recorded` is the whole difference between
        // LEAVING a space and destroying it for everyone: the fact
        // exists only when THIS account hosts the space, so a space
        // someone else provides falls straight through to the local
        // removal below and its hosted copy is untouched.
        //
        // No passkey: deprovisioning signs `/provider/remove` with this
        // device's own authority. The passkey belongs to deleting the
        // ACCOUNT, which is a different command.
        {
            let tonk = self.state().read().await.clone();
            // The account's home service: a command has no request behind
            // it to carry one, and the space was provided where the
            // account syncs, which for a browser signed in through another
            // deployment is not the one this worker is served from.
            let origin = super::customer::home_service_origin(&tonk).await;
            if super::customer::space_provider_recorded(&tonk, &subject).await
                && let Ok(origin) = origin
                && let Err(error) =
                    super::customer::deprovision_consumer(&tonk, &origin, &subject).await
            {
                // Reported, not fatal: the local removal still runs, so
                // the row disappears and the service copy is reconciled
                // by the next sweep rather than blocking the person.
                log!(
                    "RemoveSpace '{}' could not be deprovisioned: {}",
                    subject,
                    error
                );
            }
        }
        match remove_space_inner(self.state(), &subject).await {
            Err(error) => {
                log!("RemoveSpace '{}' failed: {}", subject, error);
                report_space_removal(
                    self.state(),
                    &receipt,
                    "failed",
                    "Couldn't remove this space. Try again.",
                )
                .await;
                Err(Failure::new("Couldn't remove this space. Try again."))
            }
            Ok(kept) => {
                let detail = if kept { KEPT_UNSENT } else { "" };
                report_space_removal(self.state(), &receipt, "removed", detail).await;
                Done::with(subject.this())
            }
        }
    }
}

/// What a person is told of a space that was removed and whose storage stays.
const KEPT_UNSENT: &str = "Anything you had not sent is kept on this device.";

async fn report_space_removal(
    state: &AppState,
    receipt: &dialog_corpus::Entity,
    status: &str,
    detail: &str,
) {
    let tonk = state.read().await;
    if let Err(error) = tonk
        .reactor
        .profile_repository()
        .branch(&tonk.active_branch)
        .overlay()
        .assert(
            dialog_query::the!("xyz.tonk.space-removal/status")
                .of(receipt.clone())
                .is(status.to_owned())
                .cardinality(dialog_query::Cardinality::One),
        )
        .assert(
            dialog_query::the!("xyz.tonk.space-removal/detail")
                .of(receipt.clone())
                .is(detail.to_owned())
                .cardinality(dialog_query::Cardinality::One),
        )
        .write()
        .perform(&tonk.operator)
        .await
    {
        log!("RemoveSpace: failed to publish result: {error}");
    }
}

/// Remove a space device-locally, in three ordered steps:
///
/// 1. Retract its replica record from the profile meta branch
///    ([`remove_replica_from_profile`]) — the Hub row's source of
///    truth, so the space disappears immediately. This is the commit
///    point; everything after is cleanup.
/// 2. Evict the repository from the reactor cache
///    ([`Reactor::evict`](crate::Reactor::evict)) and forget it in the
///    sync work-queue ([`SyncQueue::forget`](crate::router::SyncQueue::forget)).
///    The background sync sweep unions the reactor cache with the dirty
///    set (see `drain_sync`), so both must drop the repo — a leftover
///    dirty stamp alone would resurrect it on the next drain even after
///    eviction.
/// 3. Delete local storage ([`delete_space_storage`]) — best-effort
///    and outside the state lock; a failure only orphans invisible
///    bytes, so it is logged, never surfaced. Re-evicted once more
///    afterward (see below) since the unlocked delete leaves a window
///    for a concurrent drain to re-acquire the repo.
///
/// The self-replica (subject == profile) is refused: its row is hidden
/// chrome in the Hub, and deleting the profile's own storage would take
/// every space with it.
///
/// A space that still waits for the move to this release, and has a server,
/// keeps its storage: what was written there and not sent can't have been sent
/// by this release. Whoever joins it again here finds it, and it goes with the
/// move. `true` where it was kept so, which the person is told.
pub(crate) async fn remove_space_inner(
    state: &AppState,
    subject: &Did,
) -> Result<bool, RepositoryError> {
    remove(state, subject, true).await
}

/// Remove a space as [`remove_space_inner`] does, with whatever is in it.
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
pub(crate) async fn erase_space(state: &AppState, subject: &Did) -> Result<(), RepositoryError> {
    remove(state, subject, false).await.map(drop)
}

/// Whether `subject` has a server and waits to be moved to this release. One
/// that can't be read is taken for such a space.
async fn waits_to_be_moved(tonk: &TonkState, subject: &Did) -> bool {
    let repository = tonk.reactor.repository(subject.repo_key());
    let branch = repository.branch(CONTENT_BRANCH);
    let pending = branch.migration_pending(&tonk.operator).await;
    if !pending.unwrap_or(true) {
        return false;
    }
    let opened = branch.acquire(&tonk.operator).await;
    opened.map_or(true, |opened| {
        opened.handle().upstreams().iter().next().is_some()
    })
}

async fn remove(
    state: &AppState,
    subject: &Did,
    keeps_unsent: bool,
) -> Result<bool, RepositoryError> {
    // Syncs hold no guard over the state across their round trips, so the
    // write guards below no longer wait for one of this space to finish.
    // Its gate does: closing it waits out every pull, push and sync of the
    // space in flight, and keeps a new one from starting until the space
    // is gone. Only this space's syncs wait; nothing else does.
    let gate = state.read().await.sync_queue.gate(subject.repo_key());
    let _closed = gate.write().await;
    let kept = keeps_unsent && {
        let tonk = state.read().await;
        waits_to_be_moved(&tonk, subject).await
    };
    {
        let tonk = state.write().await;
        if let Err(error) = require_real_space(&tonk, subject).await
            && replica_still_recorded(&tonk, subject).await?
        {
            return Err(RepositoryError::Internal(error.to_string()));
        }
        let _admission_mutation = tonk.admission.mutation(subject.repo_key());
        remove_replica_from_profile(&tonk, subject).await?;
        // Drain the poll the retraction scheduled so the Hub's meta
        // subscription reflects the removal (mirrors the seed completion path).
        tonk.reactor.run_scheduled_polls(&tonk.operator).await;
        tonk.reactor.evict(subject.repo_key());
        // Same repo, same lock: a dirty stamp left in the sync queue would
        // otherwise survive eviction and, on the next drain, get folded
        // into the pull set that resurrects the reactor cache entry.
        tonk.sync_queue.forget(subject.repo_key());
    }
    // Storage cleanup after the lock is released — the delete awaits
    // browser IO and must not stall other requests.
    //
    // A space's storage is keyed by routing key alone, with no profile
    // prefix, so two profiles replicating one space SHARE its storage.
    // With more than one profile on this browser the delete is skipped
    // (the replica rows above are still removed): the failure mode is
    // leaked storage, never data loss — blocks are re-fetchable for
    // sync-enabled spaces. A precise guard that consults the other
    // profiles' replica indexes is deferred. An unreadable roster skips
    // too, since sharing can't be ruled out.
    let other_profiles = {
        let tonk = state.read().await;
        match tonk
            .registry
            .read_roster(&tonk.storage, &tonk.operator)
            .await
        {
            Ok(roster) => roster.len() > 1,
            Err(error) => {
                log!("profile roster unreadable before storage delete: {error}");
                true
            }
        }
    };
    if kept {
        log!(
            "keeping storage for '{}': what was not sent may be in it",
            subject.repo_key()
        );
    } else if other_profiles {
        log!(
            "keeping storage for '{}': another profile on this browser may replicate it",
            subject.repo_key()
        );
    } else {
        delete_space_storage_for(subject.repo_key()).await;
    }

    // The delete ran unlocked, so a concurrent `drain_sync` could have
    // reached in and re-acquired the repo (e.g. to pull) while it was in
    // flight — resurrecting the cache entry and, since the IDB open races
    // the delete, potentially recreating an empty database right behind
    // it. Re-evict now that the delete has settled to drop any such
    // handle.
    {
        let tonk = state.write().await;
        let _admission_mutation = tonk.admission.mutation(subject.repo_key());
        tonk.reactor.evict(subject.repo_key());
    }
    Ok(kept)
}

async fn require_real_space(tonk: &TonkState, subject: &Did) -> Result<(), TonkWorkerError> {
    let entity = Replica::new(tonk.profile.did(), subject.clone())
        .this()
        .clone();
    let meta = tonk
        .reactor
        .profile_repository()
        .branch(&tonk.active_branch)
        .acquire(&tonk.operator)
        .await
        .map_err(|error| TonkWorkerError::Internal(format!("open profile meta: {error}")))?;
    let rows: Vec<Replica> = meta
        .handle()
        .query()
        .select(Query::<Replica> {
            this: Term::from(entity),
            subject: Term::var("subject"),
            profile: Term::var("profile"),
            kind: Term::var("kind"),
        })
        .perform(&tonk.operator)
        .try_vec()
        .await
        .map_err(|error| TonkWorkerError::Internal(format!("replica kind query: {error:?}")))?;
    if rows
        .iter()
        .any(|replica| replica.kind == Replica::repository_kind())
    {
        Ok(())
    } else {
        Err(TonkWorkerError::Forbidden(
            "system replicas are ineligible for user-space controls".to_string(),
        ))
    }
}

/// Retract every fact keyed on `subject`'s replica entity from the
/// profile repository's meta branch — the reverse of
/// [`record_replica_in_profile`]. Selecting the entity's actual claims
/// (rather than re-asserting typed concepts to retract) sweeps every
/// stamp regardless of vintage — the `Replica` fields, `SpaceStatus`,
/// a migration's `SpaceKind`, a legacy `name` — without knowing their
/// current values.
///
/// Reads and writes through the reactor's cached profile handle for the
/// same reason `record_replica_in_profile` does: the Hub reads through
/// that handle, so a commit on a separate handle would be invisible to
/// it. Broadcasts `/api/profile` like the record path.
async fn remove_replica_from_profile(
    tonk: &TonkState,
    subject: &Did,
) -> Result<(), RepositoryError> {
    use dialog_corpus::Selector;
    use futures_util::StreamExt as _;

    let entity = Replica::new(tonk.profile.did(), subject.clone())
        .this()
        .clone();

    let meta = tonk
        .reactor
        .profile_repository()
        .branch(&tonk.active_branch)
        .acquire(&tonk.operator)
        .await
        .map_err(|e| RepositoryError::Internal(format!("open profile meta: {e}")))?;

    // Removal is account-wide: profile main is shared account state, so
    // EVERY device's replica row for this subject is swept, not just
    // this device's — a surviving foreign row would resurrect the
    // directory entry through the next sweep's backfill. This device's
    // derived entity rides along in case its row is gone but stray
    // stamps remain.
    let rows: Vec<Replica> = meta
        .handle()
        .query()
        .select(Query::<Replica> {
            this: Term::var("this"),
            subject: Term::from(tonk_schema::domain::replica::Subject(subject.this())),
            profile: Term::var("profile"),
            kind: Term::var("kind"),
        })
        .perform(&tonk.operator)
        .try_vec()
        .await
        .map_err(|e| RepositoryError::Internal(format!("replica rows query: {e:?}")))?;
    let mut entities: Vec<dialog_corpus::Entity> = rows.into_iter().map(|row| row.this).collect();
    if !entities.contains(&entity) {
        entities.push(entity);
    }

    let mut transaction = tonk
        .reactor
        .profile_repository()
        .branch(&tonk.active_branch)
        .transaction();
    let mut found = false;
    for row_entity in entities {
        let stream = meta
            .handle()
            .claims()
            .select(Selector::new().of(row_entity))
            .perform(&tonk.operator)
            .await
            .map_err(|e| RepositoryError::Internal(format!("select replica claims: {e}")))?;
        tokio::pin!(stream);
        while let Some(artifact) = stream.next().await {
            let artifact = artifact
                .map_err(|e| RepositoryError::Internal(format!("read replica claim: {e}")))?
                .to_owned()
                .map_err(|e| RepositoryError::Internal(format!("read replica claim: {e}")))?;
            found = true;
            transaction = transaction.retract(super::claim::RawClaim {
                the: artifact.the,
                of: artifact.of,
                is: artifact.is,
                policy: dialog_corpus::Cardinality::Many,
            });
        }
    }

    // The account-level directory entry hangs on the repository's own
    // entity, so it needs its own sweep — filtered to the space
    // namespace, because other facts may key on that entity too.
    // Removing it is what makes "delete space" account-wide: every
    // device's Hub lists the directory, not this device's replica row.
    let directory = meta
        .handle()
        .claims()
        .select(Selector::new().of(subject.this()))
        .perform(&tonk.operator)
        .await
        .map_err(|e| RepositoryError::Internal(format!("select directory claims: {e}")))?;
    tokio::pin!(directory);
    while let Some(artifact) = directory.next().await {
        let artifact = artifact
            .map_err(|e| RepositoryError::Internal(format!("read directory claim: {e}")))?
            .to_owned()
            .map_err(|e| RepositoryError::Internal(format!("read directory claim: {e}")))?;
        if !artifact.the.to_string().starts_with("xyz.tonk.space/") {
            continue;
        }
        found = true;
        transaction = transaction.retract(super::claim::RawClaim {
            the: artifact.the,
            of: artifact.of,
            is: artifact.is,
            policy: dialog_corpus::Cardinality::Many,
        });
    }
    if !found {
        // Nothing recorded — a stale row or a repeated submit. Not an
        // error: the desired end state (no record) already holds.
        log!("remove replica: no facts for {} in profile meta", subject);
        return Ok(());
    }

    let revision = transaction
        .commit()
        .perform(&tonk.operator)
        .await
        .map_err(|e| RepositoryError::Internal(format!("retract replica record: {e}")))?;

    broadcast(
        "/api/profile",
        &Notification {
            branch: tonk.active_branch.clone(),
            revision,
        },
    );
    Ok(())
}

/// Move `subject`'s listing from the profile branch `from` onto the
/// active one: every fact keyed on its replica entities, and the
/// `xyz.tonk.space/` facts on its directory entity, the same set
/// [`remove_replica_from_profile`] sweeps. Asserted here before it is
/// retracted there, so an interruption leaves the space listed twice
/// rather than nowhere.
pub(crate) async fn carry_replica_rows(
    tonk: &TonkState,
    from: &str,
    subject: &Did,
) -> Result<(), RepositoryError> {
    use dialog_corpus::Selector;
    use futures_util::StreamExt as _;

    let source = tonk
        .reactor
        .profile_repository()
        .branch(from)
        .acquire(&tonk.operator)
        .await
        .map_err(|e| RepositoryError::Internal(format!("open profile branch '{from}': {e}")))?;
    let rows: Vec<Replica> = source
        .handle()
        .query()
        .select(Query::<Replica> {
            this: Term::var("this"),
            subject: Term::from(tonk_schema::domain::replica::Subject(subject.this())),
            profile: Term::var("profile"),
            kind: Term::var("kind"),
        })
        .perform(&tonk.operator)
        .try_vec()
        .await
        .map_err(|e| RepositoryError::Internal(format!("replica rows query: {e:?}")))?;
    let mut entities: Vec<(dialog_corpus::Entity, Option<&str>)> =
        rows.into_iter().map(|row| (row.this, None)).collect();
    // The directory entity carries more than the space's own facts.
    entities.push((subject.this(), Some("xyz.tonk.space/")));

    let mut claims = Vec::new();
    for (entity, namespace) in entities {
        let stream = source
            .handle()
            .claims()
            .select(Selector::new().of(entity))
            .perform(&tonk.operator)
            .await
            .map_err(|e| RepositoryError::Internal(format!("select listing claims: {e}")))?;
        tokio::pin!(stream);
        while let Some(artifact) = stream.next().await {
            let artifact = artifact
                .map_err(|e| RepositoryError::Internal(format!("read listing claim: {e}")))?
                .to_owned()
                .map_err(|e| RepositoryError::Internal(format!("read listing claim: {e}")))?;
            if namespace.is_some_and(|namespace| !artifact.the.to_string().starts_with(namespace)) {
                continue;
            }
            claims.push(artifact);
        }
    }
    if claims.is_empty() {
        return Ok(());
    }

    let mut here = tonk
        .reactor
        .profile_repository()
        .branch(&tonk.active_branch)
        .transaction();
    let mut there = tonk.reactor.profile_repository().branch(from).transaction();
    for artifact in claims {
        here = here.assert(super::claim::RawClaim {
            the: artifact.the.clone(),
            of: artifact.of.clone(),
            is: artifact.is.clone(),
            policy: dialog_corpus::Cardinality::Many,
        });
        there = there.retract(super::claim::RawClaim {
            the: artifact.the,
            of: artifact.of,
            is: artifact.is,
            policy: dialog_corpus::Cardinality::Many,
        });
    }
    let revision = here
        .commit()
        .perform(&tonk.operator)
        .await
        .map_err(|e| RepositoryError::Internal(format!("list {subject} here: {e}")))?;
    there
        .commit()
        .perform(&tonk.operator)
        .await
        .map_err(|e| RepositoryError::Internal(format!("unlist {subject} from '{from}': {e}")))?;

    broadcast(
        "/api/profile",
        &Notification {
            branch: tonk.active_branch.clone(),
            revision,
        },
    );
    Ok(())
}

/// Delete a space's local storage: its IndexedDB database (archive,
/// memory, credential, certificate object stores) and, best-effort, an
/// OPFS blob subtree at `current/<key>` — the path dialog-storage's
/// FileSystem provider would use under its `Directory::Current`
/// mapping, if a `WebSpace` wired one up. At the currently pinned
/// dialog-storage revision it doesn't: the web space keeps everything
/// in the IndexedDB database, so the OPFS removal below is a
/// forward-compatible no-op that quietly settles via its `catch` when
/// the directory doesn't exist. The database name is exactly the
/// routing key.
///
/// Inline JS rather than web-sys: `deleteDatabase` and recursive
/// `removeEntry` have no plumbing here, and the whole operation is two
/// promise chains. Never rejects — each half settles on error/absence.
/// `onblocked` also resolves: the worker's own pooled connection closes
/// itself on the `versionchange` the delete fires (see
/// [`crate::patch_idb_versionchange`]), after which the browser
/// completes the delete; waiting for the completion event would hang if
/// another tab pins the database open.
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
#[wasm_bindgen::prelude::wasm_bindgen(inline_js = r#"
export function delete_space_storage(name) {
    const database = new Promise((resolve) => {
        const request = indexedDB.deleteDatabase(name);
        request.onsuccess = request.onerror = request.onblocked = () => resolve();
    });
    const blobs = navigator.storage.getDirectory()
        .then((root) => root.getDirectoryHandle('current'))
        .then((dir) => dir.removeEntry(name, { recursive: true }))
        .catch(() => {});
    return Promise.all([database, blobs]);
}
"#)]
extern "C" {
    /// Delete the IndexedDB database and OPFS blob directory for a
    /// space's routing key. Resolves once both halves settle; never
    /// rejects.
    fn delete_space_storage(name: &str) -> js_sys::Promise;
}

/// Delete a space's local storage by routing key, on whatever this host
/// uses for it. Best-effort on every host: a failure orphans invisible
/// bytes, never loses visible state (the replica retraction has already
/// committed by the time this runs).
///
/// On the web this is the IndexedDB/OPFS delete above. Natively
/// dialog-storage exposes no way to unmount-and-delete a space from a
/// `Storage<NativeSpace>` pool yet, so the bytes stay behind — the same
/// leaked-bytes outcome the web path deliberately accepts when another
/// profile shares the storage. Logged so the leak is visible; grows a
/// real implementation when dialog-storage grows the capability.
async fn delete_space_storage_for(key: &str) {
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    {
        let _ = wasm_bindgen_futures::JsFuture::from(delete_space_storage(key)).await;
    }
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    {
        log!("space '{key}' removed; its local storage is left behind (no native delete yet)");
    }
}

/// Delete the storage a legacy hidden account repository left behind.
/// Its content synced with the same remote profile main now follows, so
/// everything it held is recoverable by pulling.
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
pub(crate) async fn delete_legacy_storage(key: &str) {
    delete_space_storage_for(key).await;
}

/// Toggle the durable `enabled` preference on the replica and publish the
/// matching live status to the chip's overlay.
///
/// The preference is a per-replica boolean keyed on this device's replica
/// entity (`(profile, subject)`), committed on the space content branch — the
/// branch the SW syncs. The chip reads the `status` overlay (`state:here`, same
/// branch), so the command also publishes status on BOTH pause and resume so
/// the chip reflects the change immediately.
///
/// Split out from [`PauseSyncHandler::run`] so the `?` early-return funnels
/// into the single `log!` there.
async fn run_pause_sync(
    env: &crate::router::CommandEnv,
    repo: &str,
    branch: &str,
) -> Result<(), TonkWorkerError> {
    use tonk_schema::ReplicaSyncEnabled;

    let tonk = env.state().read().await;

    // The durable key: this device's replica entity, derived from `(profile,
    // subject)` — the subject DID comes straight off the branch handle.
    let session = tonk
        .reactor
        .repository(repo)
        .branch(branch)
        .acquire(&tonk.operator)
        .await
        .map_err(|e| TonkWorkerError::NotFound(format!("{repo}/{branch} not found: {e}")))?;
    let subject = session.handle().of().clone();
    require_real_space(&tonk, &subject).await?;
    let replica = Replica::new(tonk.profile.did(), subject).this().clone();

    // Toggle: read the current preference (absent → enabled, so a first click
    // pauses), flip it.
    let was_enabled = super::sync::is_sync_enabled(&tonk, repo, branch).await;
    let now_enabled = !was_enabled;
    log!(
        "PauseSync repo={} {} -> {}",
        repo,
        if was_enabled { "enabled" } else { "paused" },
        if now_enabled { "enabled" } else { "paused" }
    );

    // Commit the new preference durably on the content branch, keyed on the
    // replica entity. Through the reactor so subscriptions re-poll. `enabled` is
    // cardinality-one, so the assert supersedes the prior value.
    tonk.reactor
        .repository(repo)
        .branch(branch)
        .transaction()
        .assert(ReplicaSyncEnabled::new(replica, now_enabled))
        .commit()
        .perform(&tonk.operator)
        .await
        .map_err(|e| TonkWorkerError::Internal(format!("failed to commit sync preference: {e}")))?;

    // Update the chip's status overlay on the space branch — on both pause and
    // resume. On pause we stamp `paused` (a paused replica runs no sweep to
    // publish it). On resume we stamp `pending`; the controller's next status
    // sweep settles it to the real state (idle / local / offline).
    if now_enabled {
        super::sync::publish_sync_status_attr(&tonk, repo, branch, Replica::pending_status()).await;
    } else {
        super::sync::publish_paused_status(&tonk, repo, branch).await;
    }

    tonk.reactor.run_scheduled_polls(&tonk.operator).await;
    Ok(())
}

/// Build the [`RepositoryConfiguration`] for a space with a single
/// `main` branch, optionally synced to `remote`.
///
/// An empty (or whitespace-only) `remote` yields a local-only space —
/// the historical [`CreateSpace`](tonk_schema::command::CreateSpace)
/// behaviour. A non-empty `remote` is wired as the `origin` remote with
/// `main` tracking `origin/main`, so the space syncs from creation —
/// the same shape `init()` builds for `home`.
///
/// The URL is interpreted as a UCAN access-service endpoint (the only
/// remote scheme the UI offers): the topbar's default-service button
/// fills it with the worker origin + `/ucan/`, and a user may type any
/// other UCAN endpoint.
///
/// Shared by [`enable_sync_inner`] (called for both the create and
/// enable-sync forms) so they produce an identical remote shape.
pub(super) fn space_config(remote: &str) -> Result<RepositoryConfiguration, RepositoryError> {
    use dialog_remote_ucan::UcanAddress;

    let remote = remote.trim();
    if remote.is_empty() {
        return Ok(
            RepositoryConfiguration::default().branch("main", BranchConfiguration::default())
        );
    }
    let address = SiteAddress::from(UcanAddress::new(remote));
    Ok(RepositoryConfiguration::default()
        .remote("origin", RemoteConfiguration::new(address))
        .branch(
            "main",
            BranchConfiguration::default().upstream("origin", "main"),
        ))
}

/// Where a space on this account syncs, when nothing named a remote.
///
/// The account's recorded provider is the authority — the access service
/// names it in the registration receipt. It is written by whatever last
/// talked to the service, though, and a space created in the moment
/// after activation can beat that write; the account descriptor names
/// the same deployment and is recorded at link time, so it answers while
/// the fact catches up rather than leaving the space local-only on a
/// race.
///
/// Shared by both creation paths so they cannot disagree about where a
/// space syncs.
pub(super) async fn account_sync_remote(tonk: &TonkState) -> Option<String> {
    super::account_state::account_remote(tonk).await.ok()
}

/// Create a space local-only, split out so its `?` errors are logged
/// once at the boundary. Mirrors [`put_repository`] minus the HTTP shell.
/// Always creates a fresh repository with a minted identity; `name` is
/// only its display label. Returns the new routing key (the DID suffix)
/// so the caller can attach a remote to the identity it just created.
///
/// A sync remote is never wired here — it would make a remote/auth
/// failure abort the whole create, so the space never appears.
/// [`CreateSpaceHandler`] attaches the remote separately, after this.
pub(super) async fn create_space_inner(
    state: &AppState,
    name: &str,
    description: Option<&str>,
) -> Result<String, RepositoryError> {
    let mut seed = Zeroizing::new([0u8; 32]);
    getrandom::fill(seed.as_mut())
        .map_err(|e| RepositoryError::Internal(format!("Failed to generate signer: {}", e)))?;
    create_space_from_seed(state, name, description, seed).await
}

/// [`create_space_inner`] on a key the caller drew.
pub(super) async fn create_space_from_seed(
    state: &AppState,
    name: &str,
    description: Option<&str>,
    seed: Zeroizing<[u8; 32]>,
) -> Result<String, RepositoryError> {
    // A local-only `main`-branch space (the same config the button asks
    // for); a remote is attached afterwards by the handler.
    let configuration =
        RepositoryConfiguration::default().branch("main", BranchConfiguration::default());

    let provisioning;
    let (subject, key, branches) = {
        let tonk = state.write().await;

        // Create the repository (records the replica with status:blank).
        // `name` is the display label; the identity is freshly minted.
        let repository = create_repository_from_seed(&tonk, name, &configuration, seed).await?;
        let subject = repository.did();
        let key = subject.repo_key().to_owned();
        let branches: Vec<String> = configuration.branch.keys().cloned().collect();
        provisioning = (*tonk).clone();
        (subject, key, branches)
    };
    provision_created_space(&provisioning, &subject).await;

    // Seed + flip to initialized once the lock is released (seeding is
    // the slow part; holding the lock would stall the page).
    seed_and_initialize(state, name, description, &key, &subject, &branches).await?;
    Ok(key)
}

/// [`create_space_from_seed`] without its standard library yet: the space
/// is created and recorded, and [`seed_space`] installs the library
/// later. An agent's space is made this way, so what the approval must
/// push before it answers is the agent's grants, not the whole library.
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
pub(super) async fn create_unseeded_space_from_seed(
    state: &AppState,
    name: &str,
    seed: Zeroizing<[u8; 32]>,
) -> Result<(String, Did), RepositoryError> {
    let configuration =
        RepositoryConfiguration::default().branch("main", BranchConfiguration::default());
    // A read lock: creating mutates nothing the state holds, and a write
    // lock waits out every sync in flight, which holds its read lock
    // across its whole pull and push.
    let tonk = state.read().await;
    let repository = create_repository_from_seed(&tonk, name, &configuration, seed).await?;
    let subject = repository.did();
    let created = (*tonk).clone();
    drop(tonk);
    provision_created_space(&created, &subject).await;
    Ok((subject.repo_key().to_owned(), subject))
}

/// Install the standard library and the name of a space made by
/// [`create_unseeded_space_from_seed`], and mark it initialized.
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
pub(super) async fn seed_space(
    state: &AppState,
    name: &str,
    description: Option<&str>,
    key: &str,
    subject: &Did,
) -> Result<(), RepositoryError> {
    seed_and_initialize(state, name, description, key, subject, &["main".to_owned()]).await
}

/// Attach a sync remote to a space, idempotently, via
/// [`ensure_remote_config`] — the same helper [`attach_remote`] uses, so
/// the in-app path and the HTTP route converge on one implementation.
///
/// Called by [`CreateSpaceHandler`] after the repository exists (created
/// or pre-existing), for both the Hub "New space" and topbar "Enable
/// sync" forms. A missing repository or empty URL is a no-op (logged),
/// not an error.
///
pub(super) async fn enable_sync_inner(
    state: &AppState,
    key: &str,
    remote: &str,
) -> Result<(), RepositoryError> {
    // A clone, not a guard: the attach provisions the space with the
    // access service and records the mount in the account directory, both
    // round trips, and a guard held across them keeps a queued writer, and
    // every request behind it, waiting on the service.
    let tonk = state.read().await.clone();
    enable_sync_for_repository(&tonk, key, remote, true).await?;
    // All it holds is on this device alone until it is sent, and no commit
    // follows that would have it sent.
    tonk.sync_queue.mark_dirty(key, super::sync::now_millis());
    Ok(())
}

/// [`enable_sync_inner`] for a space just created: creating it
/// provisioned it when the customer is active, and provisioning again is
/// a round trip that answers the same.
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
pub(super) async fn attach_provisioned_remote(
    state: &AppState,
    key: &str,
    remote: &str,
) -> Result<(), RepositoryError> {
    // A clone, not a guard: the attach is a round trip, as above.
    let tonk = state.read().await.clone();
    let provisioned = super::customer::is_active(&tonk).await;
    enable_sync_for_repository(&tonk, key, remote, !provisioned).await
}

/// Attach the account provider to one existing repository.
///
/// This is the lock-free core shared by the form handler and the
/// post-reconcile local-space sweep. The caller must already know that an
/// account is ready before using it as an automatic transition; the form path
/// remains explicitly callable and reports the provider's refusal.
pub(super) async fn enable_sync_for_repository(
    tonk: &TonkState,
    key: &str,
    remote: &str,
    provision: bool,
) -> Result<(), RepositoryError> {
    if remote.trim().is_empty() {
        // Submitted with no URL — nothing to attach.
        log!("enable sync '{}': empty remote, nothing to attach", key);
        return Ok(());
    }
    let configuration = space_config(remote)?;

    // A missing repository is a no-op, not an error — defensive against a
    // stale key (e.g. an enable-sync form whose hidden repo field didn't
    // populate). The create path always runs `create_space_inner` first,
    // so the repo is present by the time this is reached on that path.
    let repository = match tonk.profile.space(key).load().perform(&tonk.operator).await {
        Ok(repository) => repository,
        Err(error) => {
            log!(
                "enable sync '{}': repository not present, skipping ({})",
                key,
                error
            );
            return Ok(());
        }
    };

    // Provision before attaching. Creation only provisions when there is
    // an active customer to provision under, so a space created during
    // onboarding has no consumer row — and an upstream attached without
    // one syncs to `subject is provisioned by an active customer (the
    // subject is not provisioned)` on every presign. This is where a
    // local-only space earns its remote, so it is where the consumer row
    // has to be created.
    //
    // Best effort ONLY for a remote that is not our access service — a
    // self-hosted endpoint or a test server is attached the same way,
    // and `/provider/add` against our own service is beside the point
    // there. But when the remote IS our service and it refuses with an
    // answer waiting will not change, attaching anyway wires the space
    // to an upstream that refuses every presign terminally: the sync
    // loop hammers it forever and a link handed out against it answers
    // "you don't have this space". That refusal fails the attach.
    let own_service = remote_is_own_service(tonk, remote).await;
    let provisioned = if provision {
        provision_space_consumer(tonk, &repository.did()).await
    } else {
        Ok(())
    };
    match provisioned {
        Ok(()) => {}
        Err(error) if own_service && !super::customer::is_retryable(&error) => {
            return Err(RepositoryError::Internal(format!(
                "enable sync '{key}': the service refused to provision this space, and \
                 attaching its own remote anyway would wire the space to an upstream \
                 that refuses every request: {error}"
            )));
        }
        Err(error) => {
            log!("enable sync '{key}': provisioning skipped: {error}");
        }
    }

    let effective = ensure_remote_config(tonk, &repository, key, &configuration).await?;

    // Mirror the EFFECTIVE mount configuration into the account
    // directory so other devices adopt what this device actually
    // syncs against: an already-configured upstream is preserved, so
    // the request's (possibly repair-supplied) address must not
    // overwrite it there.
    record_space_mount(tonk, &repository.did(), &effective, None).await;

    Ok(())
}

/// Attach `remote` only when `key` is genuinely local-only: its replica meta
/// names no remote at all.
///
/// A branch with no upstream is not sufficient evidence — a repository may
/// already carry a foreign or partially configured remote. The account sweep
/// must leave every such repository untouched. Returns whether this call made
/// the local-only -> account-hosted transition.
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
pub(super) async fn attach_account_remote_if_local(
    tonk: &TonkState,
    key: &str,
    remote: &str,
) -> Result<bool, RepositoryError> {
    let repository = match tonk.profile.space(key).load().perform(&tonk.operator).await {
        Ok(repository) => repository,
        Err(error) => {
            log!(
                "account remote reconcile '{}': repository not present, skipping ({})",
                key,
                error
            );
            return Ok(false);
        }
    };
    if repository_has_any_remote(tonk, &repository, key).await? {
        return Ok(false);
    }

    enable_sync_for_repository(tonk, key, remote, true).await?;
    Ok(true)
}

/// Whether the repository's local meta branch names any remote, regardless of
/// whether a content branch currently tracks it.
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
async fn repository_has_any_remote<C>(
    tonk: &TonkState,
    repository: &Repository<C>,
    key: &str,
) -> Result<bool, RepositoryError>
where
    C: Principal + Clone,
{
    let meta = repository
        .branch(META_BRANCH)
        .open()
        .perform(&tonk.operator)
        .await
        .map_err(|error| {
            RepositoryError::Internal(format!(
                "Failed to open meta branch for repository '{key}': {error}"
            ))
        })?;
    let replica = Replica::new(tonk.profile.did(), repository.did());
    let remotes: Vec<Remote> = meta
        .query()
        .select(Query::<Remote> {
            this: Term::var("this"),
            name: Term::var("name"),
            origin: Term::from(replica.this().clone()),
            subject: Term::var("subject"),
            address: Term::var("address"),
        })
        .perform(&tonk.operator)
        .try_vec()
        .await
        .map_err(|error| {
            RepositoryError::Internal(format!(
                "Failed to read remotes for repository '{key}': {error:?}"
            ))
        })?;
    Ok(!remotes.is_empty())
}

/// Spawn the background seed + status flip for a freshly created
/// repository. Returns immediately; the work runs after the PUT
/// response is sent.
///
/// Native hosts await this same seed operation before returning from PUT.
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
fn spawn_seed(
    state: AppState,
    display_name: String,
    key: String,
    subject: Did,
    branches: Vec<String>,
) {
    wasm_bindgen_futures::spawn_local(async move {
        if let Err(e) =
            seed_and_initialize(&state, &display_name, None, &key, &subject, &branches).await
        {
            log!("Background seed for '{}' failed: {}", key, e);
        }
        let tonk = state.read().await;
        tonk.reactor.run_scheduled_polls(&tonk.operator).await;
    });
}

/// Whether `subject` still has a recorded [`Replica`] on the profile's
/// meta branch. The replica entity is content-derived from `(profile,
/// subject)` — the same hash [`Replica::new`] uses (see
/// [`write_replica_status`]) — so its presence is checked directly rather
/// than searched for.
///
/// Guards [`seed_and_initialize`] against a `RemoveSpace` landing
/// mid-seed: [`remove_replica_from_profile`] retracts exactly this
/// record, so its absence means the space was removed while this seed
/// was in flight (either on the awaited create path or the detached
/// [`spawn_seed`] path).
async fn replica_still_recorded(tonk: &TonkState, subject: &Did) -> Result<bool, RepositoryError> {
    let entity = Replica::new(tonk.profile.did(), subject.clone())
        .this()
        .clone();
    let meta = tonk
        .reactor
        .profile_repository()
        .branch(&tonk.active_branch)
        .acquire(&tonk.operator)
        .await
        .map_err(|e| RepositoryError::Internal(format!("open profile meta: {e}")))?;
    let rows: Vec<Replica> = meta
        .handle()
        .query()
        .select(Query::<Replica> {
            this: Term::from(entity),
            subject: Term::var("subject"),
            profile: Term::var("profile"),
            kind: Term::var("kind"),
        })
        .perform(&tonk.operator)
        .try_vec()
        .await
        .map_err(|e| RepositoryError::Internal(format!("replica query: {e}")))?;
    Ok(!rows.is_empty())
}

/// If `subject`'s replica record is gone (see
/// [`replica_still_recorded`]), evict the repo from the reactor cache
/// (a mid-seed removal already evicted once, but the seed may have
/// re-acquired it since) and log; the caller returns early without
/// seeding or stamping. `stage` names the point being skipped, for the
/// log line.
async fn bail_if_space_removed(
    tonk: &TonkState,
    subject: &Did,
    key: &str,
    stage: &str,
) -> Result<bool, RepositoryError> {
    if replica_still_recorded(tonk, subject).await? {
        return Ok(false);
    }
    log!(
        "seed '{}': replica record gone (space removed mid-seed), skipping {}",
        key,
        stage
    );
    let _admission_mutation = tonk.admission.mutation(key);
    tonk.reactor.evict(key);
    Ok(true)
}

/// Seed the standard library into every branch, then flip the
/// replica's status to `initialized`. Runs in the background after
/// `put_repository` has already responded.
async fn seed_and_initialize(
    state: &AppState,
    display_name: &str,
    description: Option<&str>,
    key: &str,
    subject: &Did,
    branches: &[String],
) -> Result<(), RepositoryError> {
    // The seed can run long after the replica record was asserted (the
    // detached `spawn_seed` path, or just a slow library fetch on the
    // awaited create path), leaving a window for the user to remove the
    // space before it lands. Without this guard the seed would re-insert
    // the evicted reactor cache entry, recreate the just-deleted database
    // with seeded content, and re-stamp `SpaceStatus` on a retracted
    // entity. Checked again below, right before each status flip, since
    // removal can also land in the gap opened by the fetch/seed loop.
    {
        let tonk = state.read().await;
        if bail_if_space_removed(&tonk, subject, key, "seed").await? {
            return Ok(());
        }
    }

    if !branches.is_empty() {
        let scaffold = shipped(library::SPACE).await?.edition;

        // The name rides the record commit, not the install commit: an
        // upgrade reverts the install commit, and the name is the space's
        // own. Both are published together, so the space never shows
        // without its name.
        let name = repository_name_claims(subject, display_name, description)?;
        let tonk = state.read().await;
        for branch_name in branches {
            install_fresh_seed(&tonk, key, branch_name, scaffold.clone(), &name)
                .await
                .map_err(|e| RepositoryError::Internal(format!("seed '{branch_name}': {e}")))?;
            log!(
                "Seeded scaffold + name on '{}' branch '{}'",
                key,
                branch_name
            );
        }
        // Cheap re-check right before stamping: the fetch/seed loop above
        // awaited, opening another window for a removal to land.
        if bail_if_space_removed(&tonk, subject, key, "status stamp").await? {
            return Ok(());
        }
        write_replica_status(&tonk, subject, Replica::initialized_status(), description).await?;
    } else {
        let tonk = state.read().await;
        if bail_if_space_removed(&tonk, subject, key, "status stamp").await? {
            return Ok(());
        }
        write_replica_status(&tonk, subject, Replica::initialized_status(), description).await?;
    }
    log!("Repository '{}' initialized", key);
    Ok(())
}

/// A library to install, whole, and what says whether it may.
#[derive(Clone)]
pub(super) struct Offer {
    edition: library::Edition,
    /// When it was made (see [`tonk_library::made`]).
    made: Option<u64>,
    /// A person asked for this one, whatever stands.
    asked: bool,
}

impl Offer {
    /// `library`, of which nothing says when it was made.
    pub(super) fn of(library: impl Into<library::Edition>) -> Self {
        Self {
            edition: library.into(),
            made: None,
            asked: false,
        }
    }

    fn made(self, made: Option<u64>) -> Self {
        Self { made, ..self }
    }

    pub(super) fn asked(self) -> Self {
        Self {
            asked: true,
            ..self
        }
    }
}

impl<T: Into<library::Edition>> From<T> for Offer {
    fn from(library: T) -> Self {
        Self::of(library)
    }
}

/// The library at `source`, as this worker ships it.
async fn shipped(source: &str) -> Result<Offer, RepositoryError> {
    let library = library::edition(source)
        .await
        .map_err(|error| RepositoryError::Internal(error.to_string()))?;
    Ok(Offer::of(library).made(installs::made(source)))
}

/// Result of reconciling the system-owned profile library.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ProfileLibraryOutcome {
    /// The installed library and its resolved claims already match.
    Unchanged,
    /// No earlier profile-library definitions were present.
    Installed,
    /// Existing definitions were replaced. `deferred_cleanup` means an
    /// unrecorded or damaged legacy install may still own unknown claims that
    /// cannot safely be attributed and removed.
    Repaired { deferred_cleanup: bool },
}

/// The profile library as shipped. What it says is read off it once, and
/// only when it has to be installed: a boot that finds it installed already
/// pays for no reading.
#[derive(Clone)]
struct PreparedProfileLibrary {
    target: String,
    library: Offer,
    says: std::sync::Arc<tokio::sync::OnceCell<Says>>,
}

impl PreparedProfileLibrary {
    fn new(library: Offer) -> Self {
        Self {
            target: library.edition.version.clone(),
            library,
            says: Default::default(),
        }
    }

    async fn says(&self, tonk: &TonkState) -> Result<&Says, RepositoryError> {
        let read = || edition_says(tonk, library::PROFILE, &self.library.edition);
        self.says.get_or_try_init(read).await
    }
}

type ProfileLibraryReceipts = HashMap<String, (String, Option<dialog_repository::Revision>)>;

/// Worker-scoped profile-library input and the last profile revision whose
/// system-library claims were fully checked.
///
/// A target hash by itself is insufficient because an account pull can move
/// the branch back to stale values while retaining the install record. Pairing
/// it with the branch revision makes unchanged sweeps cheap without letting a
/// pull, profile replacement, or development asset change reuse the receipt.
#[derive(Clone, Default)]
pub(crate) struct ProfileLibraryCache {
    receipt: std::sync::Arc<std::sync::Mutex<ProfileLibraryReceipts>>,
    input: std::sync::Arc<tokio::sync::Mutex<Option<PreparedProfileLibrary>>>,
    #[cfg(test)]
    acquisitions: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    #[cfg(test)]
    acquisition_failures: std::sync::Arc<std::sync::atomic::AtomicUsize>,
}

impl ProfileLibraryCache {
    fn contains(
        &self,
        profile: &str,
        target: &str,
        revision: &Option<dialog_repository::Revision>,
    ) -> bool {
        self.receipt
            .lock()
            .map(|cached| cached.get(profile) == Some(&(target.to_owned(), revision.clone())))
            .unwrap_or(false)
    }

    fn store(
        &self,
        profile: String,
        library: String,
        revision: Option<dialog_repository::Revision>,
    ) {
        if let Ok(mut cached) = self.receipt.lock() {
            cached.insert(profile, (library, revision));
        }
    }

    async fn acquire(&self) -> Result<PreparedProfileLibrary, RepositoryError> {
        let mut cached = self.input.lock().await;
        if let Some(input) = cached.as_ref() {
            return Ok(input.clone());
        }
        #[cfg(test)]
        self.acquisitions
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        #[cfg(test)]
        if self
            .acquisition_failures
            .fetch_update(
                std::sync::atomic::Ordering::Relaxed,
                std::sync::atomic::Ordering::Relaxed,
                |remaining| remaining.checked_sub(1),
            )
            .is_ok()
        {
            return Err(RepositoryError::Internal(
                "injected profile library acquisition failure".to_owned(),
            ));
        }
        let library = shipped(library::PROFILE).await?;
        let prepared = PreparedProfileLibrary::new(library);
        *cached = Some(prepared.clone());
        Ok(prepared)
    }

    async fn replace_input(
        &self,
        tonk: &TonkState,
        library: &str,
    ) -> Result<PreparedProfileLibrary, RepositoryError> {
        // An edit is later than whatever stands.
        let library = Offer::of(library).made(Some(installs::now()));
        let prepared = PreparedProfileLibrary::new(library);
        // One that says nothing readable is refused here, not kept.
        prepared.says(tonk).await?;
        let mut cached = self.input.lock().await;
        *cached = Some(prepared.clone());
        Ok(prepared)
    }

    #[cfg(test)]
    fn acquisition_count(&self) -> usize {
        self.acquisitions.load(std::sync::atomic::Ordering::Relaxed)
    }

    #[cfg(test)]
    fn fail_next_acquisition(&self) {
        self.acquisition_failures
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
}

use dialog_reactor::installs::{self, Installed as InstalledSeed};

/// One complete installation record for the exact profile-library source.
#[derive(Clone)]
struct ProfileInstallation {
    available: tonk_schema::SeedAvailable,
    installed: tonk_schema::SeedInstalled,
}

/// Which install a source's record belongs to: a library component's own
/// (its source), or the space's main seed (`core.clj`, or a custom seed)
/// for every other source. A space runs one main seed and any number of
/// components, each recorded, upgraded and reverted on its own.
fn lineage(source: &str) -> &str {
    if library::is_component_url(source) {
        source
    } else {
        "main"
    }
}

/// Every install a space has recorded, each joined with its source.
async fn installed_seeds(
    tonk: &TonkState,
    session: &crate::reactor::BranchSession,
) -> Result<Vec<InstalledSeed>, String> {
    installs::installed(session.handle(), &tonk.operator).await
}

/// Read the main seed a space is running, if it recorded one. See
/// [`read_installed_seed_in`].
async fn read_installed_seed(
    tonk: &TonkState,
    session: &crate::reactor::BranchSession,
) -> Result<Option<InstalledSeed>, String> {
    read_installed_seed_in(tonk, session, "main").await
}

/// Read the install a space runs in `lineage` (see [`lineage`]), if it
/// recorded one.
///
/// A record a release from before wrote ([`tonk_schema::SeedInstalled`])
/// wins over a complete one: the space was then installed, at least in
/// part, the way those releases did, and only reverting every install it
/// recorded undoes that.
async fn read_installed_seed_in(
    tonk: &TonkState,
    session: &crate::reactor::BranchSession,
    in_lineage: &str,
) -> Result<Option<InstalledSeed>, String> {
    // Legacy records come first in `installed_seeds`; keep the first.
    let mut seeds = installs_in(tonk, session, in_lineage).await?;
    Ok((!seeds.is_empty()).then(|| seeds.remove(0)))
}

/// Every install in `in_lineage` that is recorded. There is more than one
/// where two devices each made theirs before they synced.
async fn installs_in(
    tonk: &TonkState,
    session: &crate::reactor::BranchSession,
    in_lineage: &str,
) -> Result<Vec<InstalledSeed>, String> {
    let mut seeds = installed_seeds(tonk, session).await?;
    seeds.retain(|seed| lineage(&seed.source) == in_lineage);
    // Tonk's own before any other a space has recorded as its main one. They
    // come in the order of their hashes, which says nothing of which it runs.
    let own = [installs::SPACE, installs::PROFILE];
    seeds.sort_by_key(|seed| !own.contains(&seed.source.as_str()));
    Ok(seeds)
}

/// The retractions that withdraw every install record standing on the
/// branch, so that after an upgrade it records one running seed, not every
/// seed it ever ran.
///
/// The install's own history cannot cover this: the record commits as the
/// link AFTER the version it names, so that version's history holds the
/// library and not its record. Both kinds are withdrawn, so a record a
/// release from before wrote beside a complete one goes too. The
/// `seed/available` half stays: it says the seed exists and where it came
/// from, which is still true of a seed no longer running.
///
/// Only the installs of one `lineage` (see [`lineage`]): upgrading a
/// component withdraws its own records, and the main seed's and other
/// components' stay.
async fn live_install_records_in(
    tonk: &TonkState,
    session: &crate::reactor::BranchSession,
    in_lineage: &str,
) -> Result<Vec<super::claim::RawClaim>, RepositoryError> {
    use dialog_corpus::Statement as _;
    use dialog_query::{Output as _, Query, Term};

    let failed = |e| RepositoryError::Internal(format!("read seed record: {e:?}"));
    let ours: std::collections::HashSet<dialog_corpus::Entity> = installed_seeds(tonk, session)
        .await
        .map_err(|e| RepositoryError::Internal(format!("read seed record: {e}")))?
        .into_iter()
        .filter(|seed| lineage(&seed.source) == in_lineage)
        .map(|seed| seed.seed)
        .collect();
    let mut changes = dialog_corpus::Changes::new();
    for record in session
        .handle()
        .query()
        .select(Query::<tonk_schema::SeedInstalled> {
            this: Term::var("this"),
            prior: Term::var("prior"),
            version: Term::var("version"),
        })
        .perform(&tonk.operator)
        .try_vec()
        .await
        .map_err(failed)?
    {
        if ours.contains(&record.this) {
            record.retract(&mut changes);
        }
    }
    for record in session
        .handle()
        .query()
        .select(Query::<tonk_schema::SeedInstall> {
            this: Term::var("this"),
            prior: Term::var("prior"),
            version: Term::var("version"),
        })
        .perform(&tonk.operator)
        .try_vec()
        .await
        .map_err(failed)?
    {
        if ours.contains(&record.this) {
            record.retract(&mut changes);
        }
    }
    let records = changes.into_instructions().into_iter();
    let records = records.filter_map(|instruction| match instruction {
        dialog_corpus::Instruction::Retract(claim) => Some(raw_claim(claim)),
        _ => None,
    });
    let mut records: Vec<_> = records.collect();
    for seed in &ours {
        records.extend(live_numbers(tonk, session, seed).await?);
    }
    Ok(records)
}

/// What a branch records of when the library `seed` was made.
async fn live_numbers(
    tonk: &TonkState,
    session: &crate::reactor::BranchSession,
    seed: &dialog_corpus::Entity,
) -> Result<Vec<super::claim::RawClaim>, RepositoryError> {
    let numbers = installs::numbers(session.handle(), seed, &tonk.operator).await;
    let numbers = numbers.map_err(RepositoryError::Internal)?;
    Ok(numbers.into_iter().map(raw_claim).collect())
}

/// Whether `library` goes in on a branch where `installed` are recorded in its
/// place, and with which number: see [`installs::place`]. Where a later one
/// stands, the pages of `space`, or with `None` of the profile, are told that
/// there is an update of tonk.
async fn admitted(
    tonk: &TonkState,
    session: &crate::reactor::BranchSession,
    (source, library): (&str, &Offer),
    installed: &[dialog_corpus::Entity],
    space: Option<&str>,
) -> Result<(bool, Option<u64>), RepositoryError> {
    let offered = (library.edition.version.as_str(), library.made);
    let place = installs::place(session.handle(), source, offered, installed, &tonk.operator);
    let (place, made) = place.await.map_err(RepositoryError::Internal)?;
    let later = !library.asked && place == installs::Place::Later;
    tonk.seed_upgrades.note_later(space, source, later);
    if library.asked {
        return Ok((true, made));
    }
    if later {
        log!("a newer tonk brought the library of {space:?} at {source}: it stays");
        super::navigate::notify_later_library(space);
    }
    Ok((place == installs::Place::Taken, made))
}

/// Tell the pages of space `key` that there is an update of tonk, where a
/// newer one gave the space its library. A sync brings that to a worker that
/// has looked at the space already ([`super::adopt::schedule_seed_upgrade`]).
pub(super) async fn tell_of_later_library(tonk: &TonkState, key: &str) {
    if let Err(error) = later_library(tonk, key).await {
        log!("the library of '{key}' was not looked at: {error}");
    }
}

/// [`tell_of_later_library`], and whether there is one.
async fn later_library(tonk: &TonkState, key: &str) -> Result<bool, String> {
    let Some(made) = tonk_library::made() else {
        return Ok(false);
    };
    let (key, session) = content_session(tonk, key)
        .await
        .map_err(|error| error.to_string())?;
    let later = installs::later(session.handle(), made, &tonk.operator).await?;
    let mut found = std::collections::BTreeSet::new();
    if !later.is_empty() {
        for installed in installed_seeds(tonk, &session).await? {
            if !later.contains(&installed.seed) || !installs::is_shipped(&installed.source) {
                continue;
            }
            // The later build can have brought the same library.
            let ours = library::edition(&installed.source).await;
            let ours = ours.map_err(|error| error.to_string())?;
            if ours.version != installed.seed.to_string() {
                found.insert(installed.source);
            }
        }
    }
    tonk.seed_upgrades.set_later(&key, &found);
    if !found.is_empty() {
        super::navigate::notify_later_library(Some(&key));
    }
    Ok(!found.is_empty())
}

/// Say again to the pages what a newer tonk gave its library, for one that
/// opened after that was found.
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
pub(crate) fn tell_later_libraries(tonk: &TonkState) {
    for space in tonk.seed_upgrades.later() {
        super::navigate::notify_later_library(space.as_deref());
    }
}

/// Check whether a newer seed is waiting for the space the command names.
///
/// Target-agnostic: the source fetch resolves through
/// `fetch_standard_library`, which already answers natively from the
/// embedded libraries, so a CLI or a test can check for an update too.
#[dialog_capability::provider]
impl dialog_capability::Provider<tonk_schema::command::CheckUpdate> for crate::router::CommandEnv {
    async fn execute(&self, command: tonk_schema::command::CheckUpdate) -> Outcome {
        let key = command.space.to_string();
        if !self.may_target_space(&key) {
            log!("CheckUpdate '{key}': refused from another space's branch");
            return Err(Failure::new(
                "a space can only check its own updates, not another space's",
            ));
        }
        let Ok(subject) = key.parse::<dialog_varsig::Did>() else {
            log!("CheckUpdate: '{key}' is not a space DID");
            return Err(Failure::new(format!("{key} is not a space's identity")));
        };
        let tonk = self.state().read().await;
        // The command's own entity marks the check in flight, so a
        // marker stranded by a crashed worker names the check that left
        // it rather than being an anonymous flag.
        let check = command.this.clone();
        if let Err(error) = check_seed_update(&tonk, &subject, check).await {
            log!("CheckUpdate '{subject}': {error}");
            return Err(Failure::new(format!(
                "couldn't check for an update: {error}"
            )));
        }
        // What the check found is recorded on the replica and the space;
        // the outcome is that the check ran.
        Done::with(command.space)
    }
}

/// Drop a space's invite row once its link has reached the clipboard.
///
/// The row lives in profile main's overlay, and the url in it carries a
/// membership seed. Cleared by dropping the entity's overlay facts
/// rather than retracting: an overlay retract records a tombstone beside
/// the assertion instead of removing it, so the row — and the seed —
/// would still read back.
#[dialog_capability::provider]
impl dialog_capability::Provider<tonk_schema::command::ForgetInvite> for crate::router::CommandEnv {
    async fn execute(&self, command: tonk_schema::command::ForgetInvite) -> Outcome {
        let space = command.space.clone();
        if !self.may_target_space(&space.to_string()) {
            log!("ForgetInvite '{space}': refused from another space's branch");
            return Err(Failure::new(
                "a space can only forget its own invite, not another space's",
            ));
        }
        let tonk = self.state().read().await;
        let main = match tonk
            .reactor
            .profile_repository()
            .branch(&tonk.active_branch)
            .acquire(&tonk.operator)
            .await
        {
            Ok(main) => main,
            Err(error) => {
                log!("ForgetInvite: open profile main: {error}");
                return Err(Failure::new(format!(
                    "couldn't open the profile to forget the invite: {error}"
                )));
            }
        };
        main.state
            .retain_overlay_entities(|overlaid| overlaid != &space);
        tonk.reactor
            .schedule_poll(std::sync::Arc::clone(&main.state));
        tonk.reactor.run_scheduled_polls(&tonk.operator).await;
        Done::with(space)
    }
}

/// Look for a newer seed without installing one.
///
/// Records the check on this device's REPLICA — the entity already
/// pairing this profile with this subject, on the profile meta branch,
/// which never replicates. That is the right scope: one device checking
/// says nothing about another, and keying on the space alone would let
/// two devices overwrite each other's answer.
///
/// What a seed IS, by contrast, is global: an available seed is asserted
/// on the space's own content branch, so one member's check informs
/// everyone rather than each device rediscovering the same bytes.
///
/// The check is the cheap half of [`upgrade_seed`] — a fetch and a hash —
/// so an affordance can offer the update and leave installing it to the
/// user.
pub(crate) async fn check_seed_update(
    tonk: &TonkState,
    subject: &Did,
    check: dialog_corpus::Entity,
) -> Result<(), RepositoryError> {
    let replica = Replica::new(tonk.profile.did(), subject.clone())
        .this()
        .clone();

    // Announce the check BEFORE the fetch, so a view can show it running
    // rather than only ever learning the outcome.
    stamp_checking(tonk, replica.clone(), check.clone()).await;

    let outcome = run_seed_check(tonk, subject).await;

    // The in-flight marker is retracted either way; what lands beside it
    // is what differs. The SAME check entity, so the retraction matches
    // the fact that was asserted.
    clear_checking(tonk, replica.clone(), check).await;
    match outcome {
        Ok(found) => {
            stamp_check_failure(tonk, replica.clone(), None).await;
            if let Some(found) = found {
                publish_available_seed(tonk, subject, &found).await;
            }
        }
        Err(error) => {
            log!("update check '{subject}': {error}");
            stamp_check_failure(tonk, replica.clone(), Some(&error)).await;
        }
    }
    stamp_checked(tonk, replica).await;
    Ok(())
}

/// A seed the check found waiting, and the installed one it supersedes.
struct FoundSeed {
    /// The waiting seed's entity — the hash of the fetched bytes.
    seed: String,
    /// Where those bytes came from.
    source: String,
    /// The installed seed it would replace.
    replaces: dialog_corpus::Entity,
}

/// Fetch the space's own source and compare it against what is installed.
///
/// `Some` when the fetched bytes hash to something other than the
/// installed seed and are not of an earlier tonk, `None` when the space is
/// already current, and `Err` with a message meant for the person when the
/// check could not run.
///
/// A space with no install record is not an error: nothing names its
/// definitions, so an upgrade could not withdraw them. The absence of an
/// install fact is itself the answer, so no failure is recorded for it.
async fn run_seed_check(tonk: &TonkState, subject: &Did) -> Result<Option<FoundSeed>, String> {
    let key = subject.repo_key();
    let session = tonk
        .reactor
        .repository(key)
        .branch(CONTENT_BRANCH)
        .acquire(&tonk.operator)
        .await
        .map_err(|e| format!("could not open this space: {e}"))?;

    let Some(current) = read_installed_seed(tonk, &session)
        .await
        .map_err(|e| format!("could not read the seed record: {e}"))?
    else {
        return Ok(None);
    };

    let library = shipped(&current.source)
        .await
        .map_err(|e| format!("could not fetch {}: {e}", current.source))?;

    let seed = library.edition.version.clone();
    if seed == current.seed.to_string() {
        return Ok(None);
    }
    // What is offered is what an upgrade would install.
    let installs = installs_in(tonk, &session, lineage(&current.source)).await?;
    let installed: Vec<_> = installs.into_iter().map(|at| at.seed).collect();
    let offered = (current.source.as_str(), &library);
    let admitted = admitted(tonk, &session, offered, &installed, Some(key));
    if !admitted.await.map_err(|error| error.to_string())?.0 {
        return Ok(None);
    }
    Ok(Some(FoundSeed {
        seed,
        source: current.source,
        replaces: current.seed,
    }))
}

/// Assert a waiting seed on the space's own content branch.
///
/// Durable and global, unlike the per-device check facts: the bytes exist
/// for everyone, so one member's check spares the rest a fetch. Only
/// `seed/available` is asserted — the install-specific half stays absent
/// until something installs it, so a waiting seed can never be mistaken
/// for a running one.
async fn publish_available_seed(tonk: &TonkState, subject: &Did, found: &FoundSeed) {
    let Ok(seed) = found.seed.parse() else {
        log!("update check: '{}' is not an entity", found.seed);
        return;
    };
    let key = subject.repo_key();
    let fact = tonk_schema::SeedAvailable {
        this: seed,
        source: tonk_schema::domain::seed::Source(found.source.clone()),
        replaces: tonk_schema::domain::seed::Replaces(found.replaces.clone()),
    };
    let commit = tonk
        .reactor
        .repository(key)
        .branch(CONTENT_BRANCH)
        .transaction()
        .assert(fact)
        .commit()
        .perform(&tonk.operator)
        .await;
    if let Err(error) = commit {
        log!("update check: record available seed: {error}");
    }
}

/// Stamp the in-flight marker on this device's replica.
///
/// Presence is the state, so clearing means retracting the attribute
/// rather than writing a "done" value — see [`clear_checking`], which
/// needs the SAME check entity this stored.
async fn stamp_checking(
    tonk: &TonkState,
    replica: dialog_corpus::Entity,
    check: dialog_corpus::Entity,
) {
    let transaction = tonk
        .reactor
        .profile_repository()
        .branch(&tonk.active_branch)
        .transaction()
        .assert(tonk_schema::ReplicaChecking {
            this: replica,
            checking: tonk_schema::domain::check::Checking(check),
        });
    commit_replica_stamp(tonk, transaction).await;
}

/// Drop the in-flight marker [`stamp_checking`] left.
///
/// A retraction matches on the VALUE as well as the entity and
/// attribute, so this has to name the same `check` that was asserted.
/// Passing anything else (the replica entity, say) retracts a fact that
/// was never stored and leaves the real marker standing, so a settled
/// check still reads as running.
async fn clear_checking(
    tonk: &TonkState,
    replica: dialog_corpus::Entity,
    check: dialog_corpus::Entity,
) {
    let transaction = tonk
        .reactor
        .profile_repository()
        .branch(&tonk.active_branch)
        .transaction()
        .retract(tonk_schema::ReplicaChecking {
            this: replica,
            checking: tonk_schema::domain::check::Checking(check),
        });
    commit_replica_stamp(tonk, transaction).await;
}

/// Record when this device's check completed.
async fn stamp_checked(tonk: &TonkState, replica: dialog_corpus::Entity) {
    let transaction = tonk
        .reactor
        .profile_repository()
        .branch(&tonk.active_branch)
        .transaction()
        .assert(tonk_schema::ReplicaChecked {
            this: replica,
            checked: tonk_schema::domain::check::Checked(js_sys::Date::now()),
        });
    commit_replica_stamp(tonk, transaction).await;
}

/// Record why this device's check failed, or clear a previous failure.
async fn stamp_check_failure(
    tonk: &TonkState,
    replica: dialog_corpus::Entity,
    failure: Option<&str>,
) {
    let transaction = tonk
        .reactor
        .profile_repository()
        .branch(&tonk.active_branch)
        .transaction();
    let transaction = match failure {
        Some(failure) => transaction.assert(tonk_schema::ReplicaCheckFailure {
            this: replica,
            failure: tonk_schema::domain::check::Failure(failure.to_owned()),
        }),
        None => transaction.retract(tonk_schema::ReplicaCheckFailure {
            this: replica,
            failure: tonk_schema::domain::check::Failure(String::new()),
        }),
    };
    commit_replica_stamp(tonk, transaction).await;
}

/// Commit one replica stamp to the profile meta branch.
///
/// Durable rather than overlay: a check's answer should survive a worker
/// restart, and replica records never replicate, so this stays device
/// local without being ephemeral.
async fn commit_replica_stamp(
    tonk: &TonkState,
    transaction: crate::reactor::TransactionBuilder<'_>,
) {
    match transaction.commit().perform(&tonk.operator).await {
        Ok(revision) => broadcast(
            "/api/profile",
            &Notification {
                branch: tonk.active_branch.clone(),
                revision,
            },
        ),
        Err(error) => log!("update check: stamp replica: {error}"),
    }
}

// Preserve authored snapshots created by older Welcome-space builds.
async fn has_welcome_snapshot(tonk: &TonkState, key: &str) -> Result<bool, RepositoryError> {
    use dialog_corpus::Selector;
    use futures_util::StreamExt as _;
    fn internal(error: impl std::fmt::Display) -> RepositoryError {
        RepositoryError::Internal(format!("welcome marker: {error}"))
    }
    let repository = tonk
        .profile
        .space(key)
        .load()
        .perform(&tonk.operator)
        .await
        .map_err(internal)?;
    let branch = repository
        .branch("main")
        .open()
        .perform(&tonk.operator)
        .await
        .map_err(internal)?;
    let stream = branch
        .claims()
        .select(
            Selector::new()
                .the("xyz.tonk.onboarding/imported".parse().map_err(internal)?)
                .of("id:tonk/onboarding-v2/welcome".parse().map_err(internal)?),
        )
        .perform(&tonk.operator)
        .await
        .map_err(internal)?;
    tokio::pin!(stream);
    Ok(stream.next().await.transpose().map_err(internal)?.is_some())
}

/// Bring a space's seed up to the one this worker ships, if it is behind,
/// and put back what an earlier release's upgrade overwrote in it.
///
/// A space on the shipped seed that no upgrade ever touched is left alone,
/// which is the common case: this runs on every mount. See
/// [`install_seed`] for what an upgrade writes and what it leaves alone.
pub(crate) async fn upgrade_seed(tonk: &TonkState, key: &str) -> Result<bool, RepositoryError> {
    // The install commits below write into the branch directly; a branch an
    // earlier release wrote is moved to this release's format first, once per
    // process, as every read and commit through the reactor does. Its record
    // of what is installed is read after that, for the move changes it.
    let (key, _) = content_session(tonk, key).await?;
    let content = tonk.reactor.repository(&key).branch(CONTENT_BRANCH);
    if let Err(error) = super::query::move_once(tonk, content).await {
        log!("seed upgrade: migrating '{key}' failed: {error}");
    }
    let Some((key, session, current)) = installed_seed(tonk, &key).await? else {
        return Ok(false);
    };

    // Re-fetch the space's OWN source, not the shipped one. A space on a
    // custom seed follows that seed; comparing against the shipped one would
    // force it onto the built-in library on its next mount.
    let library = shipped(&current.source).await?;
    let upgraded = install_seed(tonk, &key, &session, current, library).await?;
    Ok(upgrade_components(tonk, &key, &session).await? | upgraded)
}

/// Bring every component space `key` installed up to its shipped version,
/// each from its own source, as [`upgrade_seed`] does after the seed.
/// Whether any of them changed.
async fn upgrade_components(
    tonk: &TonkState,
    key: &str,
    session: &crate::reactor::BranchSession,
) -> Result<bool, RepositoryError> {
    let components: Vec<InstalledSeed> = installed_seeds(tonk, session)
        .await
        .map_err(|e| RepositoryError::Internal(format!("read seed record: {e}")))?
        .into_iter()
        .filter(|seed| lineage(&seed.source) != "main")
        .collect();
    let mut upgraded = false;
    for component in components {
        let library = shipped(&component.source).await?;
        upgraded |= install_seed(tonk, key, session, component, library).await?;
    }
    Ok(upgraded)
}

/// Install the library component at `source` into the branch `branch` of
/// space `key`, or bring the installed one up to the shipped version. A
/// component is an install of its own beside the space's main seed (see
/// [`lineage`]): recorded, upgraded on mount and reverted like a seed, with
/// any number installed at once. `Ok(false)` when it is installed and
/// current.
///
/// A person asks for it, so it goes in over a later one too.
pub(super) async fn install_component(
    tonk: &TonkState,
    key: &str,
    branch: &str,
    source: &str,
) -> Result<bool, RepositoryError> {
    let library = shipped(source).await?.asked();
    let session = tonk
        .reactor
        .repository(key)
        .branch(branch)
        .acquire(&tonk.operator)
        .await
        .map_err(|e| RepositoryError::Internal(format!("open '{key}' branch '{branch}': {e}")))?;
    let current = read_installed_seed_in(tonk, &session, source)
        .await
        .map_err(|e| RepositoryError::Internal(format!("read seed record: {e}")))?;
    match current {
        Some(current) => install_seed(tonk, key, &session, current, library).await,
        None => {
            install_fresh_from(tonk, key, branch, source, library, &[]).await?;
            Ok(true)
        }
    }
}

/// The content branch of space `key`, and the spelling it is mounted under.
async fn content_session(
    tonk: &TonkState,
    key: &str,
) -> Result<(String, crate::reactor::BranchSession), RepositoryError> {
    // Replicas exist under either key spelling — legacy mounts used the
    // bare suffix, newer ones the full did:key URI — so try the given
    // spelling and fall back to the other before reporting a miss.
    let found = match tonk
        .reactor
        .repository(key)
        .branch(CONTENT_BRANCH)
        .acquire(&tonk.operator)
        .await
    {
        Ok(session) => (key.to_owned(), session),
        Err(first) => {
            let alternate = match key.strip_prefix("did:key:") {
                Some(suffix) => suffix.to_string(),
                None => format!("did:key:{key}"),
            };
            let session = tonk
                .reactor
                .repository(&alternate)
                .branch(CONTENT_BRANCH)
                .acquire(&tonk.operator)
                .await
                .map_err(|_| RepositoryError::Internal(format!("open '{key}': {first}")))?;
            (alternate, session)
        }
    };
    Ok(found)
}

/// The content branch of the space `key` names, under whichever key
/// spelling opens it, and the seed it runs.
///
/// `None` for a space an upgrade must not touch: a Welcome snapshot, or a
/// space seeded before seeds were recorded.
async fn installed_seed(
    tonk: &TonkState,
    key: &str,
) -> Result<Option<(String, crate::reactor::BranchSession, InstalledSeed)>, RepositoryError> {
    let (key, session) = content_session(tonk, key).await?;

    // Older onboarding builds recorded their composite inputs as core.yaml.
    // Replaying that library over the imported app replaces its home alias.
    // Snapshot spaces have no single replaceable library; preserve their
    // authored state, including custom home aliases and agent-page changes.
    if has_welcome_snapshot(tonk, &key)
        .await
        .map_err(|e| RepositoryError::Internal(format!("read welcome marker: {e}")))?
    {
        return Ok(None);
    }

    let current = read_installed_seed(tonk, &session)
        .await
        .map_err(|e| RepositoryError::Internal(format!("read seed record: {e}")))?;

    let Some(current) = current else {
        // No record: a space seeded before this worker tracked one. Its
        // definitions are whatever it was created with and nothing names
        // them, so an upgrade would have to guess what to withdraw.
        log!("seed upgrade: '{key}' predates the seed record, leaving it alone");
        return Ok(None);
    };
    Ok(Some((key, session, current)))
}

/// Move a space from the seed it runs to `library`: uninstall the old one,
/// install the new one, and record what was installed. A later library than
/// `library` stays (see [`admitted`]), and that is no commit.
///
/// Three staged commits behind one publish. The install gets a commit of its
/// own because a commit records only what it changes: an install written in
/// the same commit as the uninstall records nothing for a claim the two
/// libraries share, so the next upgrade cannot revert it, and a definition a
/// later library changed or dropped stays behind with its old fields merged
/// into the new ones. After the uninstall commit nothing of the old library
/// is left, so the install commit holds every claim of the new one, and the
/// next upgrade reverts exactly that commit. The record names the install's
/// version, which exists only once that commit is staged, so it takes the
/// third. One publish makes all three visible together: no reader ever sees
/// the space without a library.
///
/// The library is asserted as analyzed on its own (see
/// [`install_claims_for`]), and commit-time induction runs over it: the routes
/// and the space home it ships as commands are written only where the space
/// has not written its own, in the install commit with the rest. [`uninstall_claims`] is what the uninstall reverts; the space's own
/// facts are never among them.
pub(super) async fn install_seed(
    tonk: &TonkState,
    key: &str,
    session: &crate::reactor::BranchSession,
    current: InstalledSeed,
    library: impl Into<Offer>,
) -> Result<bool, RepositoryError> {
    let library = library.into();
    let shipped = library.edition.version.clone();
    let in_lineage = lineage(&current.source).to_owned();
    let source = current.source;
    // Every install the space runs, unless the shipped one is all there is.
    // An offline device can have installed one beside another's, and what an
    // upgrade withdraws the record of it has to take back too.
    let behind = || async {
        let installs = installs_in(tonk, session, &in_lineage).await;
        let installs =
            installs.map_err(|e| RepositoryError::Internal(format!("read seed record: {e}")))?;
        let behind = installs.iter().find(|at| at.seed.to_string() != shipped);
        let Some(prior) = behind.map(|at| at.seed.to_string()) else {
            return Ok::<_, RepositoryError>(None);
        };
        let installed: Vec<_> = installs.iter().map(|at| at.seed.clone()).collect();
        let offered = (source.as_str(), &library);
        let (admitted, made) = admitted(tonk, session, offered, &installed, Some(key)).await?;
        Ok(admitted.then_some((prior, installs, made)))
    };
    if behind().await?.is_none() {
        return Ok(false);
    }
    // A library of an earlier release that came late is among what is behind.
    // The move takes it back, so it goes first.
    let content = tonk.reactor.repository(key).branch(CONTENT_BRANCH);
    super::query::convert_late_on(tonk, content).await;
    if session.state.keeps_late() {
        // It waits for the server, or for its person. Laid over what is there,
        // the new library would stand beside that one, whose conversion then
        // takes it for the space's own. The next mount tries again.
        // One who may only read could send neither: both come from a writer.
        log!("seed upgrade: '{key}' waits until what came late to it is converted");
        return Ok(false);
    }
    let install = install_claims_for(tonk, &source, &library.edition).await?;
    let subject = space_entity(key)?;

    // The writer lock the evaluate path takes, so another committer lines up
    // behind the three commits. A sync can still advance the head before the
    // publish. The record is then read again, because the commit that won may
    // be another member's upgrade.
    let _committing = session.transactor().lock().await;
    // Read the record again under the lock: an upgrade that held it first
    // may have moved the space already, and uninstalling from the record
    // read before would revert an install the space no longer runs.
    let Some((mut prior, mut installs, mut made)) = behind().await? else {
        return Ok(false);
    };
    let mut attempt = 0;
    loop {
        let uninstall = uninstall_claims(tonk, session, &installs, &in_lineage, &subject).await?;
        // Asked of the space as it stands, before the last install is taken
        // back: after that, what it wrote reads as taken away.
        let install = without_theirs(tonk, session, &source, &install).await?;
        let beside = given_way(tonk, session, &source, &install).await?;
        let record = |installed: &dialog_corpus::history::Version| {
            installs::record(&shipped, &source, &prior, made, installed)
        };
        match stage_reinstall(tonk, session, &uninstall, &install, &beside, &record, &[]).await {
            Ok(_) => {
                log!(
                    "seed upgrade: '{key}' moves from {prior} to {shipped}: reverted {}, installed {}",
                    uninstall.len(),
                    install.facts.len()
                );
                break;
            }
            Err(error) => {
                retry_after_race(tonk, key, session, &mut attempt, error).await?;
                match behind().await? {
                    Some(fresh) => (prior, installs, made) = fresh,
                    None => return Ok(false),
                }
            }
        }
    }
    session.poll(&tonk.operator).await;
    Ok(true)
}

/// Install `library` on a branch that has none yet, with `own` — facts of
/// the space's own, such as its name — riding the record commit.
///
/// The same staging as an upgrade with nothing to uninstall: the library in
/// one commit, the record and `own` in the next, both published at once, so
/// the space never shows without its name and the next upgrade can revert
/// the install commit without touching the name.
pub(super) async fn install_fresh_seed(
    tonk: &TonkState,
    key: &str,
    branch: &str,
    library: impl Into<library::Edition>,
    own: &[super::claim::RawClaim],
) -> Result<(), RepositoryError> {
    let library = Offer::of(library).made(installs::made(library::SPACE));
    install_fresh_from(tonk, key, branch, library::SPACE, library, own).await
}

/// Start `branch` of `key` with the standard library and nothing else: a
/// branch begun empty rather than from another branch. It carries the
/// library a new space does, recorded as the same first install, so the
/// branch upgrades like any space's content branch.
pub(super) async fn seed_empty_branch(
    tonk: &TonkState,
    key: &str,
    branch: &str,
) -> Result<(), RepositoryError> {
    let library = shipped(library::SPACE).await?;
    install_fresh_seed(tonk, key, branch, library.edition, &[]).await
}

/// [`install_fresh_seed`] for a library fetched from `source`, recorded as
/// that source's first install: the main seed's, or a component's (see
/// [`lineage`]).
pub(super) async fn install_fresh_from(
    tonk: &TonkState,
    key: &str,
    branch: &str,
    source: &str,
    library: Offer,
    own: &[super::claim::RawClaim],
) -> Result<(), RepositoryError> {
    let install = install_claims_for(tonk, source, &library.edition).await?;
    let seed = library.edition.version.clone();
    let reference = tonk.reactor.repository(key).branch(branch);
    // The install commits through the session's handle, not the reactor's
    // commit, so the once-per-process move of a branch an earlier release
    // wrote runs here.
    super::query::move_once(tonk, reference)
        .await
        .map_err(|e| {
            RepositoryError::Internal(format!("migrate '{key}' branch '{branch}': {e}"))
        })?;
    let session = reference
        .acquire(&tonk.operator)
        .await
        .map_err(|e| RepositoryError::Internal(format!("open '{key}' branch '{branch}': {e}")))?;
    let _committing = session.transactor().lock().await;
    let record = |installed: &dialog_corpus::history::Version| {
        installs::record(&seed, source, SEED_NONE, library.made, installed)
    };
    let install = without_theirs(tonk, &session, source, &install).await?;
    let beside = given_way(tonk, &session, source, &install).await?;
    let mut attempt = 0;
    while let Err(error) =
        stage_reinstall(tonk, &session, &[], &install, &beside, &record, own).await
    {
        retry_after_race(tonk, key, &session, &mut attempt, error).await?;
    }
    session.poll(&tonk.operator).await;
    Ok(())
}

/// `install`, of the library at `source`, without the data that the space has
/// made its own ([`installs::yielding`]).
async fn without_theirs(
    tonk: &TonkState,
    session: &crate::reactor::BranchSession,
    source: &str,
    install: &Says,
) -> Result<Says, RepositoryError> {
    let theirs = installs::yielding(session.handle(), source, &install.facts, &tonk.operator);
    let theirs = theirs.await.map_err(RepositoryError::Internal)?;
    let mut install = install.clone();
    install.facts.retain(|fact| !theirs.contains(fact));
    Ok(install)
}

/// Of what `install`, of the library at `source`, stores, what gives way to
/// the space's own views (see [`installs::given_way`]).
async fn given_way(
    tonk: &TonkState,
    session: &crate::reactor::BranchSession,
    source: &str,
    install: &Says,
) -> Result<Vec<Fact>, RepositoryError> {
    installs::given_way(session.handle(), source, &install.facts, &tonk.operator)
        .await
        .map_err(RepositoryError::Internal)
}

/// Stage `uninstall`, then `install`, then the record `record` writes for the
/// install's version together with `own`, and `beside` taken back, and publish
/// the three at once. Answers the head that leaves.
///
/// The uninstall commit is skipped when there is nothing to revert, as on a
/// space's first install.
async fn stage_reinstall(
    tonk: &TonkState,
    session: &crate::reactor::BranchSession,
    uninstall: &[super::claim::RawClaim],
    install: &Says,
    beside: &[Fact],
    record: SeedRecord<'_>,
    own: &[super::claim::RawClaim],
) -> Result<dialog_repository::Revision, dialog_repository::CommitError> {
    let operator = &tonk.operator;
    let first = session.handle().transaction();
    let installed = if uninstall.is_empty() {
        with_library(first, install)
            .commit()
            .perform(operator)
            .await?
    } else {
        let reverted = uninstall.iter().map(|claim| Fact {
            the: claim.the.clone(),
            of: claim.of.clone(),
            is: claim.is.clone(),
        });
        let first = first.retract(Stored(reverted.collect()));
        let reverted = first.commit().perform(operator).await?;
        with_library(reverted.transaction(), install)
            .commit()
            .perform(operator)
            .await?
    };
    let version = installed.version();
    let mut last = installed.transaction().retract(Stored(beside.to_vec()));
    for instruction in record(&version) {
        last = match instruction {
            dialog_corpus::Instruction::Assert(fact, _)
            | dialog_corpus::Instruction::AssertThrough(fact, _) => last.assert(claimed(fact)),
            dialog_corpus::Instruction::Retract(fact) => last.retract(claimed(fact)),
        };
    }
    for claim in own {
        last = last.assert(claim.clone());
    }
    last.commit()
        .perform(operator)
        .await?
        .publish()
        .perform(operator)
        .await
}

/// What records an install, given the version its commit was minted at.
type SeedRecord<'a> =
    &'a (dyn Fn(&dialog_corpus::history::Version) -> Vec<dialog_corpus::Instruction> + Sync);

/// `fact` as a claim beside whatever else its cell holds.
fn claimed(fact: Fact) -> super::claim::RawClaim {
    super::claim::RawClaim {
        the: fact.the,
        of: fact.of,
        is: fact.is,
        policy: dialog_corpus::Cardinality::Many,
    }
}

/// Claims gathered for a transaction that is not open yet.
///
/// A transaction reads and commits against the revision its branch stood
/// at when it was opened, and is refused if the head moved meanwhile.
/// Recording a repository's remotes and upstreams moves `meta`, which is
/// the registry, while the claims that mirror them are being gathered. So
/// they are gathered here, and the transaction is opened once the branch
/// has stopped moving, with all of them at once.
#[derive(Default)]
struct StagedChanges(dialog_corpus::Changes);

impl StagedChanges {
    /// These changes with `claim` asserted.
    fn assert<C: dialog_corpus::Statement>(mut self, claim: C) -> Self {
        self.0.assert(claim);
        self
    }

    /// The changes, to assert on a transaction.
    fn into_changes(self) -> dialog_corpus::Changes {
        self.0
    }
}

/// `transaction` with what `install` says written and its commands
/// dispatched: commit-time induction reads the commands, and the commit keeps
/// only what the rules they trigger write.
fn with_library<Line: dialog_repository::Line>(
    transaction: dialog_repository::Transaction<Line>,
    install: &Says,
) -> dialog_repository::Transaction<Line> {
    let mut transaction = transaction.assert(Stored(install.facts.clone()));
    for command in &install.commands {
        transaction = transaction.dispatch(command.clone());
    }
    transaction
}

/// What an upgrade reverts: every claim the installs it replaces asserted,
/// and the record of the install it replaces.
///
/// A complete install's commit holds its whole library, so reverting that
/// commit is enough. An install written before installs were complete
/// recorded only what it changed, and the definitions it carried over are in
/// the commits of the installs before it. Such a space reverts every install
/// it recorded, once, along with the routes libraries pinned to fixed
/// entities back then ([`LEGACY_ROUTES`]), and is complete from then on.
///
/// Facts about the space itself stay. A space's first install carried its
/// name beside the library, and reverting that withdrew the name with
/// nothing to put it back.
///
/// So do the claims another installed library asserted too. A component
/// declares what it uses of core again (the same concepts, the same
/// attributes), and a fact has no owner: reverting one library's copy would
/// take it from the library still relying on it.
///
/// So does a document an install brought, a notebook or a table: it is the
/// space's own from then on ([`installs::is_document`]).
async fn uninstall_claims(
    tonk: &TonkState,
    session: &crate::reactor::BranchSession,
    installs: &[InstalledSeed],
    in_lineage: &str,
    subject: &dialog_corpus::Entity,
) -> Result<Vec<super::claim::RawClaim>, RepositoryError> {
    let mut versions = Vec::new();
    for install in installs {
        if install.complete {
            versions.push(install.version.clone());
        } else {
            versions.extend(recorded_install_versions(tonk, session, &install.source).await?);
        }
    }
    // What the other installed libraries declare, which this one leaves.
    // Read from their documents, not their install histories: an install
    // commit records only what it changed, so a component installed after
    // core holds none of what core already asserted, though it declares it.
    let mut seen = std::collections::HashSet::new();
    for other in installed_seeds(tonk, session)
        .await
        .map_err(|e| RepositoryError::Internal(format!("read seed record: {e}")))?
        .into_iter()
        .filter(|seed| lineage(&seed.source) != in_lineage)
    {
        for claim in declared_by(tonk, &other).await {
            seen.insert(claim_identity(&claim));
        }
    }
    let mut claims = Vec::new();
    for version in &versions {
        for claim in assertions_at_version(tonk, session, version).await? {
            if &claim.of == subject || claim.the.as_str().starts_with(SEED_RECORD_PREFIX) {
                continue;
            }
            // A document that a library brought is the space's from then on,
            // and the next install writes none over it.
            let fact = Fact {
                the: claim.the.clone(),
                of: claim.of.clone(),
                is: claim.is.clone(),
            };
            if installs::is_document(&fact) {
                continue;
            }
            if seen.insert(claim_identity(&claim)) {
                claims.push(claim);
            }
        }
    }
    if installs.iter().any(|install| !install.complete) {
        for claim in live_claims(tonk, session, &LEGACY_ROUTES).await? {
            if seen.insert(claim_identity(&claim)) {
                claims.push(claim);
            }
        }
    }
    claims.extend(live_install_records_in(tonk, session, in_lineage).await?);
    Ok(claims)
}

/// What the library an install was fetched from declares, as this worker
/// ships it. Empty when it cannot be read (a seed whose source is offline):
/// an upgrade of another library then protects less, and goes on.
async fn declared_by(tonk: &TonkState, seed: &InstalledSeed) -> Vec<super::claim::RawClaim> {
    let library = match shipped(&seed.source).await {
        Ok(library) => library,
        Err(error) => {
            log!(
                "seed upgrade: '{}' unreadable, not protected: {error}",
                seed.source
            );
            return Vec::new();
        }
    };
    match install_claims_for(tonk, &seed.source, &library.edition).await {
        Ok(claims) => claims.facts.into_iter().map(claimed).collect(),
        Err(error) => {
            log!(
                "seed upgrade: '{}' unanalyzable, not protected: {error}",
                seed.source
            );
            Vec::new()
        }
    }
}

pub(super) use dialog_reactor::installs::LEGACY_ROUTES;

/// Every claim currently on `entities`.
async fn live_claims(
    tonk: &TonkState,
    session: &crate::reactor::BranchSession,
    entities: &[&str],
) -> Result<Vec<super::claim::RawClaim>, RepositoryError> {
    let facts = installs::standing(session.handle(), entities, &tonk.operator).await;
    let facts = facts.map_err(RepositoryError::Internal)?;
    Ok(facts.into_iter().map(raw_claim).collect())
}

fn raw_claim(fact: dialog_corpus::Fact) -> super::claim::RawClaim {
    super::claim::RawClaim {
        the: fact.the,
        of: fact.of,
        is: fact.is,
        policy: dialog_corpus::Cardinality::Many,
    }
}

/// A claim's `(attribute, entity, value)`, for telling repeats apart.
fn claim_identity(claim: &super::claim::RawClaim) -> (String, String, String) {
    (
        claim.the.to_string(),
        claim.of.to_string(),
        format!("{:?}", claim.is),
    )
}

/// The claims naming a new space, which ride its first install's record
/// commit rather than the install commit an upgrade reverts.
pub(super) fn repository_name_claims(
    subject: &Did,
    display_name: &str,
    description: Option<&str>,
) -> Result<Vec<super::claim::RawClaim>, RepositoryError> {
    let of: dialog_corpus::Entity = subject
        .as_str()
        .parse()
        .map_err(|e| RepositoryError::Internal(format!("space subject: {e}")))?;
    let attribute = |name: &str| {
        name.parse::<dialog_corpus::Relation>()
            .map_err(|e| RepositoryError::Internal(format!("attribute '{name}': {e}")))
    };
    let mut claims = vec![super::claim::RawClaim {
        the: attribute("xyz.tonk.repo/name")?,
        of: of.clone(),
        is: dialog_corpus::Value::String(display_name.to_owned()),
        policy: dialog_corpus::Cardinality::One,
    }];
    if let Some(description) = description.map(str::trim).filter(|value| !value.is_empty()) {
        claims.push(super::claim::RawClaim {
            the: attribute("xyz.tonk.repo/description")?,
            of,
            is: dialog_corpus::Value::String(description.to_owned()),
            policy: dialog_corpus::Cardinality::One,
        });
    }
    Ok(claims)
}

/// Refresh the head after a commit lost a race to a sync, or give up after
/// a few tries; any other error is returned as is.
async fn retry_after_race(
    tonk: &TonkState,
    key: &str,
    session: &crate::reactor::BranchSession,
    attempt: &mut usize,
    error: dialog_repository::CommitError,
) -> Result<(), RepositoryError> {
    const RETRY_LIMIT: usize = 4;
    if !error.to_string().contains("Version mismatch") || *attempt + 1 >= RETRY_LIMIT {
        return Err(RepositoryError::Internal(format!(
            "install seed '{key}': {error}"
        )));
    }
    *attempt += 1;
    session
        .handle()
        .refresh(&tonk.operator)
        .await
        .map_err(|e| RepositoryError::Internal(format!("refresh '{key}': {e}")))
}

/// The entity a space's own facts are about: its subject DID, whichever
/// key spelling names it.
fn space_entity(key: &str) -> Result<dialog_corpus::Entity, RepositoryError> {
    let did = if key.starts_with("did:key:") {
        key.to_owned()
    } else {
        format!("did:key:{key}")
    };
    did.parse()
        .map_err(|e| RepositoryError::Internal(format!("'{key}' names no space: {e}")))
}

/// The attribute prefix of an install record's facts, which describe the
/// install rather than the library.
use dialog_reactor::installs::RECORD as SEED_RECORD_PREFIX;

/// Materialize every assertion written by one recorded seed commit.
async fn assertions_at_version(
    tonk: &TonkState,
    session: &dialog_reactor::BranchSession,
    version: &str,
) -> Result<Vec<super::claim::RawClaim>, RepositoryError> {
    let facts = installs::written(session.handle(), version, &tonk.operator).await;
    let facts = facts.map_err(RepositoryError::Internal)?;
    Ok(facts.into_iter().map(raw_claim).collect())
}

#[cfg(test)]
use dialog_reactor::installs::encode_version as encode_seed_version;

/// The entity standing for "no seed yet" — what a first install records as
/// its predecessor, so `prior` is present on every seed rather than absent
/// on the first.
use dialog_reactor::installs::NONE as SEED_NONE;

/// Fetch a served library file's bytes: the document itself, or a file a
/// library document includes (see [`super::library`]). Read from this
/// worker's immutable generation first, then from the network with the
/// HTTP cache sidestepped.
#[cfg(all(
    target_arch = "wasm32",
    target_os = "unknown",
    not(feature = "hosted-writer")
))]
pub(super) async fn fetch_library_bytes(url: &str) -> Result<Vec<u8>, TonkWorkerError> {
    use wasm_bindgen::JsCast;
    use wasm_bindgen_futures::JsFuture;
    use web_sys::{Request, RequestCache, RequestInit, Response};

    if let Some(bytes) = crate::cache::immutable_asset_bytes(url)
        .await
        .map_err(|e| {
            TonkWorkerError::Internal(format!("read {url} from worker generation: {e:?}"))
        })?
    {
        return Ok(bytes);
    }
    if let Some(bytes) = crate::cache::downloaded_library_bytes(url).await {
        return Ok(bytes);
    }

    let init = RequestInit::new();
    init.set_cache(RequestCache::NoStore);
    let request = Request::new_with_str_and_init(&crate::cache::asset_url(url), &init)
        .map_err(|e| TonkWorkerError::Internal(format!("standard library request: {e:?}")))?;

    // The origin's service worker, or a Web Worker beside an inline view.
    let global: web_sys::WorkerGlobalScope = js_sys::global()
        .dyn_into()
        .map_err(|_| TonkWorkerError::Internal("not in a worker scope".to_owned()))?;
    let response: Response = JsFuture::from(global.fetch_with_request(&request))
        .await
        .and_then(|v| v.dyn_into())
        .map_err(|e| TonkWorkerError::Internal(format!("fetch {url}: {e:?}")))?;
    if !response.ok() {
        return Err(TonkWorkerError::Internal(format!(
            "fetch {url} returned HTTP {}",
            response.status()
        )));
    }
    let kind = response.headers().get("content-type").ok().flatten();
    if super::library::is_missing(url, kind.as_deref()) {
        return Err(TonkWorkerError::NotFound(format!(
            "the library has no {url}"
        )));
    }
    let buffer = JsFuture::from(
        response
            .array_buffer()
            .map_err(|e| TonkWorkerError::Internal(format!("library arrayBuffer(): {e:?}")))?,
    )
    .await
    .map_err(|e| TonkWorkerError::Internal(format!("library body: {e:?}")))?;
    Ok(js_sys::Uint8Array::new(&buffer).to_vec())
}

/// Build out a repository from a [`RepositoryConfiguration`].
///
/// Runs the full create-side pipeline in a single pass:
///
/// 1. `profile.space(name).create()` — allocate a new
///    signer-owned repository in dialog-db.
/// 2. Delegate repository access to the profile and save the
///    delegation, so future operations authenticated by the
///    profile can reach the repo.
/// 3. Open the `meta` branch and start a transaction, seeded
///    with the [`Replica`] concept and a [`TonkBranch`] for the
///    meta branch itself.
/// 4. For each configured remote: create it at the dialog layer
///    *and* assert the corresponding [`TonkRemote`] concept on
///    the transaction. Concepts are kept keyed by remote name
///    so the upstream-linking step can find them.
/// 5. For each configured branch: open it at the dialog layer
///    and assert a [`TonkBranch`]. If the config names an
///    upstream, wire it at the dialog layer and assert the
///    corresponding [`TrackingBranch`].
/// 6. Commit the meta transaction — one commit containing
///    every concept, so the metadata lands atomically.
///
/// Interleaving dialog mutations with meta assertions keeps
/// both sides in lockstep and means we never have to
/// "reconstruct what we just built" as a second pass.
///
/// Returns the opened [`Repository<SignerCredential>`] so the
/// caller can still introspect it (e.g. to build a response
/// body) without a separate load. The caller is responsible
/// for existence-checking before calling — this function
/// assumes the name is free.
pub async fn create_repository(
    tonk: &TonkState,
    display_name: &str,
    configuration: &RepositoryConfiguration,
) -> Result<Repository, RepositoryError> {
    let mut seed = Zeroizing::new([0u8; 32]);
    getrandom::fill(seed.as_mut())
        .map_err(|e| RepositoryError::Internal(format!("Failed to generate signer: {}", e)))?;
    create_repository_from_seed(tonk, display_name, configuration, seed).await
}

/// [`create_repository`] for a space whose key the caller drew: an
/// agent space signs its first session with the same seed before it is
/// sealed to the account here.
pub(super) async fn create_repository_from_seed(
    tonk: &TonkState,
    display_name: &str,
    configuration: &RepositoryConfiguration,
    seed: Zeroizing<[u8; 32]>,
) -> Result<Repository, RepositoryError> {
    // A space always delegates to an ACCOUNT: the passkey-derived root
    // once one is persisted, else this device's onboarding account,
    // which is a real account custodied locally rather than by WebAuthn
    // (`plan/onboarding-accreditation.md`).
    //
    // It used to fall back to the profile's own device key, which made a
    // pre-account space differ in shape from every other one and left
    // `adopt_profile_spaces` to reconcile the difference at sign-in.
    // Delegating to an account from the start means enrolling a passkey
    // is an account key ROTATION, the same operation a compromised
    // passkey needs, rather than a bespoke migration.
    let owner = match super::identity::local_root(tonk).await {
        Ok(root) => root.root_did,
        Err(TonkWorkerError::RootRequired) => {
            // Minting the grant here as well as the account: the device
            // signs on the account's behalf, so a space delegated to an
            // account this device cannot prove for would be unusable.
            crate::onboarding::grant_device(tonk)
                .await
                .map_err(|error| {
                    RepositoryError::Internal(format!("failed to grant the device: {error}"))
                })?;
            crate::onboarding::did(tonk)
                .await
                .map_err(|error| {
                    RepositoryError::Internal(format!(
                        "failed to open the onboarding account: {error}"
                    ))
                })?
                .ok_or_else(|| {
                    RepositoryError::Internal(
                        "the onboarding account did not materialise".to_string(),
                    )
                })?
        }
        Err(error) => {
            return Err(RepositoryError::Internal(format!(
                "failed to load local root: {error}"
            )));
        }
    };

    // 1. Generate the repository's credential up front so its
    // `did:key` is its stable identity. The repository's routing
    // and storage key is that DID's suffix (`did.repo_key()`); the
    // user-typed `display_name` is only a label, seeded later into the
    // repository's own `tonk/repository` concept. Generating the signer
    // first (rather than letting `.create()` mint one) is what lets the
    // name derive from the DID instead of the other way around.
    // The seed is drawn by the caller rather than inside `generate`, so it
    // can be sealed to the account below; the signer imports from it the
    // same way an account root does (non-extractable on the web target), so
    // the credential the repository stores is the shape it always was.
    let signer = Ed25519Signer::import(&*seed)
        .await
        .map_err(|e| RepositoryError::Internal(format!("Failed to generate signer: {}", e)))?;
    let did = signer.did();
    let key = did.repo_key();

    // The seed sealed to the account is the ONLY copy of the space secret
    // that outlives this function: the repository stores the verifier, and
    // every later act on the space proves through `space -> account ->
    // device`, the way a joined replica does. So the custody row lands
    // before anything else does, and a seed that cannot be custodied is a
    // space that is not created.
    if !super::account_state::custody_seed(tonk, &did, SeedKind::Space, seed).await {
        return Err(RepositoryError::Internal(
            "the space seed could not be custodied under the account".to_string(),
        ));
    }

    let space_credential = tonk_account::peer::mount_verifier(
        tonk.profile.storage(),
        tonk.registry.space_location(key),
        &did,
    )
    .await
    .map_err(|e| {
        RepositoryError::Internal(format!("Failed to create repository '{}': {}", key, e))
    })?;
    let repository = Repository::from(space_credential);
    log!("Repository created. DID: {}", repository.did());

    // 2. The space's authority, delegated to the owner. Taking it into
    //    custody had it delegate to the account the peer acts for, so an
    //    owner that is that account takes that delegation: a second one,
    //    minted here, would leave two for proving to choose between. An
    //    owner the peer does not act for (an onboarding account before
    //    sign-in) is delegated to from the signer this function holds.
    let custodied = match tonk.profile.authority().await {
        Ok(account) if account == owner => super::rotation::proven(tonk, &did, &owner)
            .await
            .ok()
            .filter(|chain| chain.issuer() == &did && chain.proofs().count() == 1),
        _ => None,
    };
    let prefix = match custodied {
        Some(chain) => chain,
        None => {
            let minter = Repository::from(signer);
            minter
                .access()
                .claim(&minter)
                .delegate(owner.clone())
                .perform(&tonk.operator)
                .await
                .map_err(|e| {
                    RepositoryError::Internal(format!(
                        "Failed to delegate repo access to profile: {}",
                        e
                    ))
                })?
                .into_chain()
        }
    };

    tonk.profile
        .access()
        .save(UcanDelegation(prefix.clone()))
        .perform(&tonk.operator)
        .await
        .map_err(|e| RepositoryError::Internal(format!("Failed to save repo delegation: {}", e)))?;
    // The same authority, retained into the account space. The profile's own
    // access branch above is what makes this space usable HERE; the account is
    // what makes it recoverable on the next device, since a device regains
    // access by pulling the account rather than by fetching an artifact.
    super::account_state::retain_space_delegation(tonk, &prefix).await;

    // The billing half of the same act, provisioning the space with the
    // access service, is a round trip to that service, so it is not done
    // here: a caller holds the state guard across this function. Each
    // caller runs [`provision_created_space`] once it has let go.

    let prefix_bytes = prefix.to_bytes().map_err(|error| {
        RepositoryError::Internal(format!(
            "Failed to serialize space root delegation: {error}"
        ))
    })?;
    tonk.profile
        .secrets()
        .site(format!("{SPACE_ROOT_SITE_PREFIX}{}", repository.did()))
        .save(prefix_bytes)
        .perform(&tonk.profile)
        .await
        .map_err(|error| {
            RepositoryError::Internal(format!("Failed to persist space root delegation: {error}"))
        })?;

    // 3-7. Wire up the meta branch and register the replica. The
    // replica is a name-less membership index; its identity (`subject`)
    // is the repository DID. The `display_name` is only threaded for log
    // context — the name itself is seeded into the repository's own
    // `tonk/repository` concept by the caller's seed step.
    // The opener of a freshly created repo is its founder.
    record_repository_meta(
        tonk,
        &repository,
        display_name,
        configuration,
        MemberRole::FOUNDER,
    )
    .await?;

    Ok(repository)
}

/// Provision a space [`create_repository`] just made as a consumer of the
/// access service, depositing its root delegation as the consent.
///
/// A round trip to that service, so the caller passes a clone of the state
/// rather than a guard over it: a create that held the guard here kept
/// every other request waiting on the service, as long as its timeout.
///
/// Only for an ACTIVE customer. A device has an account from first boot
/// (the onboarding account), so "an account exists" says nothing about
/// whether the access service will serve this subject: until the user
/// enrols an email and confirms it, `/provider/add` refuses and the space
/// would be left wired to a remote that answers 403 on every presign. A
/// space created in that window is local-only by design, and the share
/// button provisions it on demand.
///
/// Best effort, as the rest of the create is not: a space is usable the
/// moment its delegations exist locally, and a retryable refusal is queued.
pub(crate) async fn provision_created_space(tonk: &TonkState, subject: &Did) {
    if !super::customer::is_active(tonk).await {
        log!("space '{subject}' created local-only: no active customer to provision it under");
        return;
    }
    let prefix = match space_root_prefix(tonk, subject).await {
        Ok(prefix) => prefix,
        Err(error) => return log!("consumer provisioning skipped: {error}"),
    };
    if let Err(error) = super::customer::provision_or_defer(tonk, subject, &prefix, None).await {
        log!("consumer provisioning skipped: {error}");
    }
}

/// Provision owned `subject` under this profile's account, repairing a stale
/// consent first. Indirect joined authority keeps its existing provider.
///
/// A space created before sign-in mints its consent to the account the
/// profile held THEN — the onboarding account — and the stored chain
/// does not change when the real account arrives. Presenting it earns
/// `consent was issued to <onboarding>, not the invoking customer`, and
/// treating that refusal as skippable wired spaces to remotes that then
/// refused every presign terminally, with an invite already handed out:
/// the recipient met "you don't have this space" while this device's
/// sync hammered an unprovisionable upstream. The rotation sweep is the
/// repair — it re-issues from the space's own key — so when the stored
/// audience is not the current root it runs HERE, before anything is
/// presented, rather than whenever the next boot chore gets to it.
pub(crate) async fn provision_space_consumer(
    tonk: &TonkState,
    subject: &Did,
) -> Result<(), TonkWorkerError> {
    let held = match space_root_prefix(tonk, subject).await {
        // A joined prefix is `space -> ... -> account`, not the direct
        // `space -> account` consent used to provision an owned space.
        // `/provider/add` consumes its FIRST proof, whose audience belongs
        // to the inviter, and correctly refuses it for this customer.
        // Leave that provider alone. This is not an access check: minting
        // and sync still prove their authority through the full chain.
        Ok(prefix) if prefix.proofs().nth(1).is_some() => return Ok(()),
        Ok(prefix) => match super::identity::root_did(tonk).await {
            Ok(root) if prefix.audience() != &root => None,
            _ => Some(prefix),
        },
        // A space created before sign-in may have persisted no prefix at
        // all — there was no account to delegate to. The rotation sweep
        // below mints and installs it from the sealed seed.
        Err(TonkWorkerError::NotFound(_)) => None,
        Err(error) => return Err(error),
    };
    let prefix = match held {
        Some(current) => current,
        None => {
            log!("{subject}: consent missing or audienced to a retired account; re-issuing");
            super::rotation::rotate_from_onboarding(tonk).await;
            space_root_prefix(tonk, subject).await?
        }
    };
    super::customer::provision_consumer(tonk, subject, &prefix, None).await
}

/// Whether `remote` is the access service this profile's account syncs
/// with — where it provisions, and so the one party whose provisioning
/// refusal is authoritative ([`super::customer::home_service_origin`]).
/// A foreign remote (self-hosted, a test server) is attached and shared
/// without asking that service's opinion.
pub(super) async fn remote_is_own_service(tonk: &TonkState, remote: &str) -> bool {
    let Ok(own) = super::customer::home_service_origin(tonk).await else {
        return false;
    };
    url::Url::parse(remote)
        .map(|remote| remote.origin() == own.origin())
        .unwrap_or(false)
}

/// Load the provider-neutral `space → … → root` prefix saved at creation or join.
pub(crate) async fn space_root_prefix(
    tonk: &TonkState,
    subject: &Did,
) -> Result<DelegationChain, TonkWorkerError> {
    space_root_prefix_of(&tonk.profile, subject).await
}

/// [`space_root_prefix`] as `profile` keeps it: each branch's peer keeps
/// the chains of the spaces listed on that branch.
pub(crate) async fn space_root_prefix_of(
    profile: &crate::worker::DefaultProfile,
    subject: &Did,
) -> Result<DelegationChain, TonkWorkerError> {
    let bytes = profile
        .secrets()
        .site(format!("{SPACE_ROOT_SITE_PREFIX}{subject}"))
        .load::<Vec<u8>>()
        .perform(profile)
        .await
        .map_err(|error| {
            if crate::credential::is_missing(&error) {
                TonkWorkerError::NotFound(
                    "space root delegation is not persisted on this device".to_string(),
                )
            } else {
                TonkWorkerError::Internal(format!("failed to load space root delegation: {error}"))
            }
        })?;
    DelegationChain::try_from(bytes.as_slice()).map_err(|error| {
        TonkWorkerError::Internal(format!("stored space root delegation is invalid: {error}"))
    })
}

/// Move `meta`, the meta branch of the space at `key` opened for a direct
/// write, to this release's storage format when an earlier release laid it
/// out. The meta commits in this module go through dialog's `Branch`
/// directly rather than the reactor, so they run the migration every
/// reactor commit runs first ([`BranchReference::migrate_once`]); a commit
/// into a branch an earlier release wrote is refused otherwise. It runs on
/// the handle the write uses, not the reactor's cached one: a cached entry
/// made here would hold a head the write then moves past, and the
/// admission cache stamps that head. The reactor learns the head on its
/// next refresh. A failure is logged, and the commit that follows reports
/// the refusal.
///
/// [`BranchReference::migrate_once`]: dialog_reactor::BranchReference::migrate_once
async fn migrate_meta(meta: &dialog_repository::Branch, key: &str, tonk: &TonkState) {
    if let Err(error) =
        dialog_reactor::migrate(meta, &super::library::Shipped, &tonk.operator).await
    {
        log!("migrating the meta branch of '{key}' failed: {error}");
    }
}

/// Lay down the meta-branch facts and profile-side index for an
/// already-opened repository.
///
/// Steps 3-7 of the original `create_repository` pipeline, lifted
/// into a helper so both the local-create path
/// ([`create_repository`]) and the invite-claim path can share
/// it. Generic over the credential type because the claim path
/// uses a verifier-only [`Credential`] (the local replica has the
/// invited subject's DID but no signing key — the operator/profile
/// authority signs commits, not the repo credential).
///
/// Caller is responsible for steps 1 and 2 (creating the
/// repository in dialog, and persisting any access delegation —
/// either via `repository.access().claim().delegate()` for self-
/// owned repos or via `profile.access().save(invite_chain)` for
/// invited replicas).
///
/// Does not touch the content-branch roster — see
/// [`record_repository_meta`] for the wrapper that also records
/// membership.
pub(crate) async fn record_replica_local_meta<C>(
    tonk: &TonkState,
    repository: &Repository<C>,
    _display_name: &str,
    configuration: &RepositoryConfiguration,
) -> Result<(), RepositoryError>
where
    C: Principal + Clone,
{
    // No remote is recorded that this build may not reach, whichever way
    // it was asked for: an invite names its service inside its chain.
    for remote in configuration.remote.values() {
        if let SiteAddress::Ucan(address) = &remote.address {
            super::trial::admit(address.endpoint()).map_err(RepositoryError::Internal)?;
        }
    }

    // The repository's routing/storage key is its DID suffix; the
    // `display_name` is only used for log context here.
    let did = repository.did();
    let key = did.repo_key();
    let _admission_mutation = tonk.admission.mutation(key);

    // 3. Open the meta branch and start the single transaction
    // that will carry every concept describing the repository.
    // Seed it with the replica record and the meta branch's own
    // `Branch` fact — the meta branch is a real branch of this
    // replica, so it belongs in the enumeration like any other.
    let meta = repository
        .branch(META_BRANCH)
        .open()
        .perform(&tonk.operator)
        .await
        .map_err(|e| RepositoryError::Internal(format!("Failed to open meta branch: {}", e)))?;
    migrate_meta(&meta, key, tonk).await;

    // Local replica of this repository. The display name is not stored
    // here — it lives in the repository's own `tonk/repository` concept
    // on its content branch (written with the first install's record, see
    // `repository_name_claims`).
    let replica = Replica::new(tonk.profile.did(), repository.did());

    // Membership is NOT recorded here. The meta branch is device-local
    // and never replicates, so a roster on it would only ever show the
    // local profile. The shared roster lives on the content branch (see
    // `record_membership_on_content`), written by the create + claim paths.
    let mut transaction = StagedChanges::default()
        .assert(replica.clone())
        .assert(replica.branch(META_BRANCH));

    // 4. Create remotes at the dialog layer and assert their
    // concepts on the same transaction. Stash each created
    // `ConnectedReplica` alongside its `Remote` concept so the
    // branch loop below can resolve upstream references without
    // a second `.load()` round-trip against dialog — we just
    // created these remotes, so the data we'd load is still in
    // hand.
    let mut remotes: HashMap<String, (ConnectedReplica, Remote)> =
        HashMap::with_capacity(configuration.remote.len());

    for (remote_name, remote_config) in &configuration.remote {
        // Subject defaults to the local repo's DID — that's the
        // existing `RemoteConfiguration` convention (remote
        // repository subject == local subject unless explicitly
        // overridden).
        let subject = remote_config
            .subject
            .clone()
            .unwrap_or_else(|| repository.did());

        if let Some(existing) =
            super::remotes::find(repository, remote_name.as_str(), &tonk.operator)
                .await
                .map_err(|e| RepositoryError::Internal(e.to_string()))?
            && (existing.subject != subject || existing.address != remote_config.address)
        {
            return Err(RepositoryError::InvalidConfiguration(format!(
                "Remote '{}' is already configured differently",
                remote_name
            )));
        }
        let remote = super::remotes::RecordedRemote {
            subject: subject.clone(),
            address: remote_config.address.clone(),
        }
        .connect(&tonk.operator)
        .await
        .map_err(|e| {
            RepositoryError::Internal(format!("Failed to create remote '{}': {}", remote_name, e))
        })?;

        log!("Remote '{}' prepared", remote_name);

        let concept = replica.remote(remote_name.as_str(), subject, &remote_config.address);
        transaction = transaction.assert(concept.clone());
        if let Some(revocation_url) = &remote_config.revocation_url {
            transaction =
                transaction.assert(RemoteExecution::new(&concept, revocation_url.as_str()));
        }
        remotes.insert(remote_name.clone(), (remote, concept));
    }

    // 5. Open each branch at the dialog layer and assert its
    // `TonkBranch` concept. If the branch names an upstream,
    // wire it through dialog and assert a `TrackingBranch` link
    // on the same transaction. An upstream that references an
    // unknown remote is a user-facing configuration error —
    // surface it as `InvalidConfiguration` (400), not Internal.
    for (branch_name, settings) in &configuration.branch {
        let branch = repository
            .branch(branch_name.as_str())
            .open()
            .perform(&tonk.operator)
            .await
            .map_err(|e| {
                RepositoryError::Internal(format!("Failed to open branch '{}': {}", branch_name, e))
            })?;

        transaction = transaction.assert(replica.branch(branch_name.as_str()));

        if let Some(upstream) = &settings.upstream {
            // Look up the remote we just created in step 4
            // instead of doing another `.load()` round-trip
            // against dialog. If the upstream names a remote
            // that wasn't in the configuration, that's a
            // user-facing configuration error (400), not an
            // internal failure.
            let (remote, concept) = remotes.get(&upstream.remote).ok_or_else(|| {
                RepositoryError::InvalidConfiguration(format!(
                    "Upstream for branch '{}' references unknown remote '{}'",
                    branch_name, upstream.remote
                ))
            })?;

            let target = remote
                .branch(upstream.branch.as_str())
                .open()
                .perform(&tonk.operator)
                .await
                .map_err(|e| {
                    RepositoryError::Internal(format!(
                        "Failed to open remote branch '{}/{}': {}",
                        upstream.remote, upstream.branch, e
                    ))
                })?;

            // A configured upstream replaces the one configured before: a
            // branch tracks the one remote branch its configuration names.
            tonk_account::peer::repoint_upstream(&branch, &target, &tonk.operator)
                .await
                .map_err(|e| {
                    RepositoryError::Internal(format!(
                        "Failed to set upstream for branch '{}': {}",
                        branch_name, e
                    ))
                })?;
            log!(
                "Upstream for branch '{}' set to {}/{}",
                branch_name,
                upstream.remote,
                upstream.branch
            );

            // Mirror the upstream wiring on the meta side.
            // Both halves of the link need to land on the meta
            // branch: the remote-side `Branch` concept
            // (otherwise the upstream pointer has no target to
            // resolve to on read) and the `TrackingBranch` that
            // connects them.
            let tracked = concept.branch(upstream.branch.as_str());
            transaction = transaction
                .assert(tracked.clone())
                .assert(replica.branch(branch_name.as_str()).set_upstream(&tracked));
        }
    }

    // 6. Commit the meta transaction. Everything above has
    // already happened at the dialog layer; committing here
    // makes the schema view of it land atomically. `meta` is the
    // repository's registry too, which recording the upstreams above
    // moved, so the commit builds on the head that left.
    meta.refresh(&tonk.operator).await.map_err(|e| {
        RepositoryError::Internal(format!("Failed to refresh meta for '{}': {}", key, e))
    })?;
    let changes = transaction.into_changes();
    let revision = meta
        .transact(|transaction| {
            std::future::ready(Ok::<_, dialog_repository::CommitError>(
                transaction.assert(changes.clone()),
            ))
        })
        .perform(&tonk.operator)
        .await
        .map_err(|e| {
            RepositoryError::Internal(format!(
                "Failed to commit meta for repository '{}': {}",
                key, e
            ))
        })?;
    log!("Wrote meta facts for repository '{}'", key);

    // Notify listeners of `/api/repository/{key}` that the repo's
    // representation changed. The broadcast mirrors the endpoint
    // the data is served from (keyed by the DID suffix); UIs
    // subscribed on that path pick up the change without a reload.
    // Fires after the commit so listeners only see durable state.
    broadcast(
        &format!("/api/repository/{key}"),
        &Notification {
            branch: META_BRANCH.to_string(),
            revision,
        },
    );

    Ok(())
}

/// Prepare repository-local metadata, then expose the replica in the profile
/// index with its initial installing status.
pub(crate) async fn record_replica_meta<C>(
    tonk: &TonkState,
    repository: &Repository<C>,
    display_name: &str,
    configuration: &RepositoryConfiguration,
) -> Result<(), RepositoryError>
where
    C: Principal + Clone,
{
    record_replica_local_meta(tonk, repository, display_name, configuration).await?;
    record_replica_visibility(
        tonk,
        display_name,
        &repository.did(),
        ReplicaListing::Publish(Replica::blank_status()),
    )
    .await?;
    record_space_mount(tonk, &repository.did(), configuration, Some(display_name)).await;
    // Only on the creation path: `record_space_mount` also runs for
    // joined spaces, and a founding stamp there would claim this
    // account made a space it was merely invited to.
    record_space_founded(tonk, &repository.did()).await;
    super::adopt::stamp_space_locality(tonk, &repository.did()).await;
    Ok(())
}

/// Stamp who founded a space and when, onto its directory entity.
///
/// Best effort, like the mount record beside it: a space is usable the
/// moment its delegations exist, and a missing founding stamp costs a
/// Hub label rather than access.
async fn record_space_founded(tonk: &TonkState, subject: &Did) {
    let at = web_time::SystemTime::now()
        .duration_since(web_time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let transaction = tonk
        .reactor
        .profile_repository()
        .branch(&tonk.active_branch)
        .transaction()
        .assert(tonk_schema::SpaceFounded::new(
            subject,
            &tonk.profile.did(),
            at,
        ));
    if let Err(error) = transaction.commit().perform(&tonk.operator).await {
        log!("stamp space founding for '{subject}': {error}");
    }
}

/// Anchor wrapper so branch/remote concepts can hang off the space's
/// directory entity (`subject.this()`), giving every device the same
/// derived entities — the account-level mirror of the per-replica meta
/// records.
struct DirectoryAnchor(dialog_corpus::Entity);

impl AsRef<dialog_corpus::Entity> for DirectoryAnchor {
    fn as_ref(&self) -> &dialog_corpus::Entity {
        &self.0
    }
}

/// Mirror one repository-authored display name into the account directory.
///
/// Joined spaces can become visible before their content (and therefore their
/// name) has downloaded. The account sweep calls this after later pulls so an
/// initially nameless Hub row repairs itself without remounting the space.
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
pub(crate) async fn record_space_name(tonk: &TonkState, subject: &Did, display_name: &str) {
    let transaction = tonk
        .reactor
        .profile_repository()
        .branch(&tonk.active_branch)
        .transaction()
        .assert(tonk_schema::SpaceName::new(subject, display_name));
    if let Err(error) = transaction.commit().perform(&tonk.operator).await {
        log!("record space name for '{subject}': {error}");
    }
}

/// Mirror a space's remote/branch configuration — and optionally its
/// display name — into the account directory as plain facts on
/// directory-anchored entities, so any device can rebuild the full
/// [`RepositoryConfiguration`] from the account DB and mount the space
/// identically, non-default setups included. Individually updatable
/// like all facts; no serialized blob.
pub(crate) async fn record_space_mount(
    tonk: &TonkState,
    subject: &Did,
    configuration: &RepositoryConfiguration,
    display_name: Option<&str>,
) {
    if let Err(error) = write_space_mount(tonk, subject, configuration, display_name, None).await {
        log!("record space mount for '{subject}': {error}");
    }
}

/// First import of a created space publishes its listing and configuration together.
#[cfg(any(test, all(target_arch = "wasm32", target_os = "unknown")))]
pub(super) async fn record_created_space_mount(
    tonk: &TonkState,
    subject: &Did,
    configuration: &RepositoryConfiguration,
    display_name: Option<&str>,
) -> Result<(), RepositoryError> {
    let listing = tonk_schema::Space::new(subject, Replica::initialized_status());
    write_space_mount(tonk, subject, configuration, display_name, Some(listing)).await
}

async fn write_space_mount(
    tonk: &TonkState,
    subject: &Did,
    configuration: &RepositoryConfiguration,
    display_name: Option<&str>,
    listing: Option<tonk_schema::Space>,
) -> Result<(), RepositoryError> {
    use tonk_schema::domain::remote::Address as RemoteAddress;

    let anchor_entity = subject.this();
    let anchor = DirectoryAnchor(anchor_entity.clone());
    let mut transaction = tonk
        .reactor
        .profile_repository()
        .branch(&tonk.active_branch)
        .transaction();
    if let Some(listing) = listing {
        transaction = transaction.assert(listing);
    }
    if let Some(name) = display_name {
        transaction = transaction.assert(tonk_schema::SpaceName::new(subject, name));
    }
    let mut remote_concepts: HashMap<String, Remote> = HashMap::new();
    for (name, remote_config) in &configuration.remote {
        let target = remote_config
            .subject
            .clone()
            .unwrap_or_else(|| subject.clone());
        let concept = Remote::at(
            &anchor_entity,
            target,
            RemoteAddress::encode(&remote_config.address),
            name.as_str(),
        );
        transaction = transaction.assert(concept.clone());
        if let Some(relay) = &remote_config.revocation_url {
            transaction = transaction.assert(RemoteExecution::new(&concept, relay.as_str()));
        }
        remote_concepts.insert(name.clone(), concept);
    }
    for (branch_name, settings) in &configuration.branch {
        let local = MetaBranch::new(&anchor, branch_name.as_str());
        transaction = transaction.assert(local.clone());
        if let Some(upstream) = &settings.upstream
            && let Some(remote_concept) = remote_concepts.get(&upstream.remote)
        {
            let remote_branch = MetaBranch::new(remote_concept, upstream.branch.as_str());
            transaction = transaction
                .assert(remote_branch.clone())
                .assert(TrackingBranch::new(&local, &remote_branch));
        }
        // The queryable twin of the `home.address` the space's grants
        // carry in signed meta: the UCAN endpoint the content branch
        // syncs through, on the directory entity.
        if branch_name == "main"
            && let Some(upstream) = &settings.upstream
            && let Some(remote_config) = configuration.remote.get(&upstream.remote)
            && let SiteAddress::Ucan(ucan) = &remote_config.address
        {
            transaction =
                transaction.assert(tonk_schema::SpaceHomeAddress::new(subject, ucan.endpoint()));
        }
    }
    transaction
        .commit()
        .perform(&tonk.operator)
        .await
        .map_err(|error| RepositoryError::Internal(format!("record space mount: {error}")))?;
    Ok(())
}

/// Expose a fully prepared replica and its initialized status in one profile
/// branch commit. Repository-local metadata and content must already be usable.
///
/// This is the visibility commit: until it lands, the replica exists in
/// storage but is not in the profile index, so it never appears in the
/// Hub and nothing can navigate to it.
pub(crate) async fn record_initialized_replica_in_profile(
    tonk: &TonkState,
    subject: &Did,
) -> Result<(), RepositoryError> {
    record_replica_visibility(
        tonk,
        subject.repo_key(),
        subject,
        ReplicaListing::Publish(Replica::initialized_status()),
    )
    .await
}

/// Adoption only records this device's replica. The listing may have been
/// deleted on another device while the content pull was in flight.
pub(crate) async fn record_adopted_replica_in_profile(
    tonk: &TonkState,
    subject: &Did,
) -> Result<(), RepositoryError> {
    record_replica_visibility(
        tonk,
        subject.repo_key(),
        subject,
        ReplicaListing::AlreadyListed,
    )
    .await
}

/// Lay down the meta-branch facts and profile index, then record the
/// opening profile's membership on the content branch. The two halves
/// are split so the join/restore mount can reuse the meta half without
/// the roster write (restore must not stamp a role — see the restore
/// path).
pub async fn record_repository_meta<C>(
    tonk: &TonkState,
    repository: &Repository<C>,
    display_name: &str,
    configuration: &RepositoryConfiguration,
    role_uri: &str,
) -> Result<(), RepositoryError>
where
    C: Principal + Clone,
{
    record_replica_meta(tonk, repository, display_name, configuration).await?;
    record_membership_on_content(tonk, repository, repository.did().repo_key(), role_uri).await
}

/// Assert the opening profile's [`Membership`] + [`MemberRole`] +
/// [`MemberName`] on the repository's content branch.
///
/// The roster lives on the content branch (`main`) because that branch
/// syncs across replicas; the meta branch is local-only, so a roster
/// written there never converges. Runs on every path
/// [`record_repository_meta`] serves: on create the opener is the
/// `tonk:founder`; on join the claimer is a `tonk:member`. The member
/// is resolved via [`crate::router::account::member_did`] — the
/// account root when this profile is linked, else the device DID — so
/// a founder/member row converges across every device on the same
/// account. The membership entity is content-derived from `(member,
/// subject)`, so a repeat is a no-op; `role`/`name` are cardinality-one
/// stamps.
///
/// `key` is the repository's routing key (the `{repo}` param) so the
/// write goes through the *reactor's* cached `main` handle.
pub(crate) async fn record_membership_on_content<C>(
    tonk: &TonkState,
    repository: &Repository<C>,
    key: &str,
    role_uri: &str,
) -> Result<(), RepositoryError>
where
    C: Principal + Clone,
{
    // The opening profile is a member of this repository, stamped with
    // its role (founder on create, member on join) and named with the
    // name their profile was opened under. Keyed on the account root
    // when this profile is linked, so a founder/member row converges
    // across every device on the same account.
    let member = crate::router::account::member_did(tonk)
        .await
        .map_err(|error| match error {
            TonkWorkerError::RootRequired => RepositoryError::RootRequired,
            error => RepositoryError::Internal(error.to_string()),
        })?;
    let membership = Membership::new(member, repository.did());
    let role = if role_uri == MemberRole::FOUNDER {
        MemberRole::founder(membership.this().clone())
    } else {
        MemberRole::member(membership.this().clone())
    };
    let display_name = crate::router::profile_name::resolve_display_name(tonk).await;
    let member_name = MemberName::new(membership.this().clone(), display_name);

    // Write through the *reactor's* cached content-branch handle, not a
    // fresh `repository.branch().open()`. Background sync pulls/publishes
    // through the reactor's cached `main` handle; a commit through a
    // separate handle leaves that cached handle pinned at its old head, so
    // a later pull compares against a stale base version and the CAS fails
    // forever (`VersionMismatch`), wedging all `main` sync. Going through
    // the reactor advances the cached handle and re-polls its subscriptions.
    tonk.reactor
        .repository(key)
        .branch(CONTENT_BRANCH)
        .transaction()
        .assert(membership)
        .assert(role)
        .assert(member_name)
        .commit()
        .perform(&tonk.operator)
        .await
        .map_err(|e| {
            RepositoryError::Internal(format!("Failed to record membership on content: {}", e))
        })?;

    Ok(())
}

enum ReplicaListing {
    Publish(tonk_schema::domain::replica::Status),
    AlreadyListed,
}

/// Assert a [`Replica`] concept for a newly created repository in
/// the profile repository's meta branch.
///
/// The profile repository serves as an index of every replica the
/// profile owns; this function adds one entry to that index.
/// Idempotent at the concept layer — re-asserting the same
/// `(profile, subject)` replica is a no-op.
async fn record_replica_visibility(
    tonk: &TonkState,
    display_name: &str,
    subject: &Did,
    listing: ReplicaListing,
) -> Result<(), RepositoryError> {
    let replica = Replica::new(tonk.profile.did(), subject.clone());
    let mut transaction = tonk
        .reactor
        .profile_repository()
        .branch(&tonk.active_branch)
        .transaction();
    let status = match listing {
        ReplicaListing::Publish(status) => {
            transaction = transaction.assert(tonk_schema::Space::new(subject, status.clone()));
            status
        }
        ReplicaListing::AlreadyListed => Replica::initialized_status(),
    };
    let status = SpaceStatus::new(replica.this().clone(), status);

    // Write through the *reactor's* profile-repository handle, not a
    // fresh `Repository::from(tonk.profile.did())`. The reactor caches the
    // profile repo and its meta-branch handle (opened the first time
    // the Hub queried, at boot); a commit through a separate handle
    // leaves that cached handle pinned at its old head, so the Hub —
    // which reads through the reactor — never sees this replica. Going
    // through the reactor advances the cached handle and re-polls its
    // subscriptions, so the new space appears in the Hub immediately.
    let revision = transaction
        .assert(replica)
        .assert(status)
        .commit()
        .perform(&tonk.operator)
        .await
        .map_err(|e| {
            RepositoryError::Internal(format!(
                "Failed to record replica '{}' in profile meta: {}",
                display_name, e
            ))
        })?;
    log!("Recorded replica '{}' in profile meta", display_name);

    // The profile repo's representation — what `GET /api/profile`
    // returns — now includes this replica, so tell listeners of
    // `/api/profile`.
    broadcast(
        "/api/profile",
        &Notification {
            branch: tonk.active_branch.clone(),
            revision,
        },
    );

    Ok(())
}

async fn write_replica_status(
    tonk: &TonkState,
    subject: &Did,
    status: tonk_schema::domain::replica::Status,
    description: Option<&str>,
) -> Result<(), RepositoryError> {
    let entity = Replica::new(tonk.profile.did(), subject.clone())
        .this()
        .clone();
    let directory = tonk_schema::Space::new(subject, status.clone());
    let stamp = SpaceStatus::new(entity, status);

    let branch = tonk
        .reactor
        .profile_repository()
        .branch(&tonk.active_branch)
        .transaction();
    let mut transaction = branch.assert(stamp).assert(directory);
    if let Some(description) = description.map(str::trim).filter(|value| !value.is_empty()) {
        transaction = transaction.assert(SpaceDescription::new(subject, description));
    }
    let revision = transaction
        .commit()
        .perform(&tonk.operator)
        .await
        .map_err(|e| RepositoryError::Internal(format!("Failed to set replica status: {}", e)))?;

    broadcast(
        "/api/profile",
        &Notification {
            branch: tonk.active_branch.clone(),
            revision,
        },
    );

    Ok(())
}

/// Bootstrap the profile repository's meta branch.
///
/// Called on every worker startup. Asserts the profile's "self"
/// replica record (profile DID == subject DID) and a [`MetaBranch`]
/// concept for the meta branch itself.
///
/// A no-op when the profile has already been bootstrapped — both
/// assertions are content-addressed (entity hashes depend only on
/// `(profile, subject)` / `(replica, name)`), so re-asserting the
/// same facts produces the same entities and attribute values and
/// the dialog layer deduplicates.
pub async fn bootstrap_profile(tonk: &TonkState) -> Result<(), RepositoryError> {
    let profile_did = tonk.profile.did();
    let replica = Replica::new(profile_did.clone(), profile_did);

    // Write through the reactor's profile handle so the cached branch
    // state (which every read also goes through) advances on this
    // commit — see `record_replica_in_profile` for why a separate
    // `Repository::from` handle would leave the reader stale.
    let profile = tonk.reactor.profile_repository();
    let branch = profile.branch(&tonk.active_branch);
    let asked = async {
        match branch.may_sync(&tonk.operator).await {
            // Its person is asked on the page, which needs this worker.
            Err(dialog_reactor::ReactorError::Held { .. })
                if dialog_reactor::trial::build() == dialog_reactor::trial::Build::Release =>
            {
                Ok(true)
            }
            may => {
                may?;
                branch.moves_with_server(&tonk.operator).await
            }
        }
    };
    let waits = asked.await.map_err(|error| {
        RepositoryError::Internal(format!("Failed to bootstrap profile branch: {error}"))
    })?;
    if waits {
        // An account an earlier release left is pulled before it is moved,
        // and a commit waits for both. The server may be out of reach, never
        // answer, or refuse, and the person needs the worker all the same: to
        // confirm the account's email, or to sign out. The first stream of
        // the profile and the account's sweep move it, and the sweep then
        // reconciles the library.
        log!("the profile starts as an earlier release left it, until its account is pulled");
        super::account::publish_link(tonk).await;
        super::profiles::publish_roster(tonk).await;
        return Ok(());
    }
    branch
        .transaction()
        .assert(replica.clone())
        .assert(replica.branch(PROFILE_BRANCH))
        .commit()
        .perform(&tonk.operator)
        .await
        .map_err(|e| {
            RepositoryError::Internal(format!("Failed to bootstrap profile branch: {}", e))
        })?;
    log!("Profile branch bootstrapped");

    // Seed the lean profile library onto the profile meta branch so a
    // `<tonk-display>` reading the profile (the Hub at `/`) can resolve
    // the library's concepts and views — the `space` model and its
    // directory view — there, the same way a named repo's content
    // branch carries them. A validated target hash and branch revision
    // make unchanged boots a true no-op; native builds read the same
    // source from their embedded assets so lifecycle tests exercise the
    // same reconciliation policy.
    //
    // Best-effort: this runs again on every boot and profile
    // activation, so a failed fetch (an offline worker restart, a
    // harness that serves no library) costs a degraded Hub until the
    // next attempt — not a worker that refuses to boot or a profile
    // switch that dies half-way.
    //
    // Bounded, because every request waits for boot: a network that never
    // answers must cost a degraded Hub, not a worker that never boots.
    if let Err(error) = reconcile_profile_library_within(tonk, PROFILE_LIBRARY_BOOT_WAIT).await {
        log!("profile library reconciliation skipped: {error}");
    }
    // A fresh state, a fresh overlay: say whether this device is linked
    // on the branch it booted onto, and which other branches it could
    // switch to.
    super::account::publish_link(tonk).await;
    super::profiles::publish_roster(tonk).await;

    // Drain the poll the bootstrap commit scheduled.
    tonk.reactor.run_scheduled_polls(&tonk.operator).await;

    Ok(())
}

/// How long a boot waits for the profile library's bytes before it boots
/// without reconciling them.
const PROFILE_LIBRARY_BOOT_WAIT: web_time::Duration = web_time::Duration::from_secs(5);

/// [`reconcile_profile_library`], giving up when the library's bytes have
/// not arrived within `limit`. Only the acquisition is bounded: once the
/// bytes are here, the reconciliation's commits run to the end.
pub(crate) async fn reconcile_profile_library_within(
    tonk: &TonkState,
    limit: web_time::Duration,
) -> Result<ProfileLibraryOutcome, RepositoryError> {
    use futures_util::future::{Either, select};
    let acquire = tonk.profile_library.acquire();
    let deadline = crate::sleep(limit);
    futures_util::pin_mut!(acquire, deadline);
    let prepared = match select(acquire, deadline).await {
        Either::Left((prepared, _)) => prepared?,
        Either::Right(_) => {
            return Err(RepositoryError::Internal(format!(
                "the profile library did not arrive within {} s",
                limit.as_secs()
            )));
        }
    };
    reconcile_prepared_profile_library(tonk, prepared).await
}

/// Fetch and reconcile the lean profile library onto profile `main`.
///
/// Acquisition stays outside [`reconcile_profile_library_from`] so tests can
/// supply historical documents and acquisition failures independently.
pub(crate) async fn reconcile_profile_library(
    tonk: &TonkState,
) -> Result<ProfileLibraryOutcome, RepositoryError> {
    let prepared = tonk.profile_library.acquire().await?;
    reconcile_prepared_profile_library(tonk, prepared).await
}

/// The version of every commit that installed a library from `source` on
/// this branch, in changelog order, retired records included.
///
/// Read from the branch's own history: each install records its version
/// as a fact on the seed's entity, and a retired record's assertion is
/// still in the changelog even though the fact is gone.
async fn recorded_install_versions(
    tonk: &TonkState,
    session: &dialog_reactor::BranchSession,
    source: &str,
) -> Result<Vec<String>, RepositoryError> {
    installs::versions(session.handle(), source, &tonk.operator)
        .await
        .map_err(RepositoryError::Internal)
}

/// What [`retract_local_profile_library`] withdrew: the installations it
/// found and the claims it retracted for them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct RetractedLibrary {
    pub(crate) installations: usize,
    pub(crate) claims: usize,
}

/// Withdraw this profile's own library installations, before its first
/// contact with an account that already holds one.
///
/// A device installs the shipped library the moment it boots, long
/// before it knows which account it will join, and the account was
/// installed the same way by whichever device came first. Left alone, a
/// first contact replays the device's copy onto the account: the same
/// claims when the digests match (the merge collapses those, but not
/// the install record, whose version names this device's own commit),
/// or a second set of name bindings when they differ, which is the
/// mixed state the reconcile then has to repair by reading every
/// installation's changelog over the wire. Retracting the local
/// installation first, in a local commit, keeps the device's copy out
/// of the delta the pull replays: the account's library is what this
/// device runs from then on, and if the account's is older than the
/// running build the reconcile upgrades it through its normal path,
/// reading one installation's changelog rather than one per device.
///
/// Everything read here is local: the installation records are facts
/// on this branch, and the installing commit's changelog is this
/// device's own. The install's assertions and its records go in one
/// commit. Nothing is pushed; the sweep publishes once the pull is in.
///
/// Only for a first contact with an account that has content. A brand
/// new account has no library to take over, and a device that retracted
/// its own would join with no UI at all.
pub(crate) async fn retract_local_profile_library(
    tonk: &TonkState,
) -> Result<RetractedLibrary, RepositoryError> {
    let session = tonk
        .reactor
        .profile_repository()
        .branch(&tonk.active_branch)
        .acquire(&tonk.operator)
        .await
        .map_err(|error| {
            RepositoryError::Internal(format!(
                "open profile branch to retract the library: {error}"
            ))
        })?;
    let installations = profile_library_installations(tonk, &session).await?;
    if installations.is_empty() {
        return Ok(RetractedLibrary {
            installations: 0,
            claims: 0,
        });
    }
    // Every install this branch ever recorded, not only the live record:
    // an upgrade's commit carries just what changed, and the claims it
    // kept were written by the install before it, whose record it
    // retired. The changelog still lists that record's assertion, so the
    // whole chain is recoverable locally.
    let mut claims = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for version in recorded_install_versions(tonk, &session, library::PROFILE).await? {
        for claim in assertions_at_version(tonk, &session, &version).await? {
            let identity = (
                claim.the.to_string(),
                claim.of.to_string(),
                format!("{:?}", claim.is),
            );
            if seen.insert(identity) {
                claims.push(claim);
            }
        }
    }
    for installation in &installations {
        claims.extend(raw_seed_metadata(installation));
        claims.extend(live_numbers(tonk, &session, &installation.installed.this).await?);
    }
    let retracted = RetractedLibrary {
        installations: installations.len(),
        claims: claims.len(),
    };
    let facts = claims.into_iter().map(|claim| Fact {
        the: claim.the,
        of: claim.of,
        is: claim.is,
    });
    tonk.reactor
        .profile_repository()
        .branch(&tonk.active_branch)
        .transaction()
        .retract(Stored(facts.collect()))
        .commit()
        .perform(&tonk.operator)
        .await
        .map_err(|error| {
            RepositoryError::Internal(format!("retract the local profile library: {error}"))
        })?;
    Ok(retracted)
}

/// The branch a document is read off that says all it needs itself. Nothing is
/// ever published on it.
const UNPUBLISHED: &str = "tonk-library-unpublished";

/// The branch `name` of the profile's repository, which no other device sees.
async fn scratch(
    tonk: &TonkState,
    name: &str,
) -> Result<dialog_repository::Branch, RepositoryError> {
    let failed = |error: &dyn std::fmt::Display| RepositoryError::Internal(error.to_string());
    let profile = tonk.reactor.profile_repository();
    let profile = profile.acquire(&tonk.operator).await;
    let profile = profile.map_err(|error| failed(&error))?.repository();
    let branch = profile.branch(name).open().perform(&tonk.operator).await;
    branch.map_err(|error| failed(&error))
}

/// What `text` says on its own, whatever any branch holds: what is on a
/// branch already is not written again, so an install read off that branch
/// would lack it, and the upgrade that takes the install back would leave
/// it behind.
pub(super) async fn says(tonk: &TonkState, text: &str) -> Result<Says, RepositoryError> {
    says_over(tonk, &scratch(tonk, UNPUBLISHED).await?, text).await
}

/// What `text` says beside what `branch` says already.
async fn says_over(
    tonk: &TonkState,
    branch: &dialog_repository::Branch,
    text: &str,
) -> Result<Says, RepositoryError> {
    let failed = |error: &dyn std::fmt::Display| RepositoryError::Internal(error.to_string());
    let started = web_time::Instant::now();
    let says = Document::read(branch, text, &tonk.operator).await;
    log!(
        "library: read {} bytes of notation in {}ms",
        text.len(),
        started.elapsed().as_millis()
    );
    says.map_err(|error| failed(&error))
}

/// A branch that holds the library every space starts from, as this worker
/// ships it, and nothing else. It is written once for each version.
async fn space_library(tonk: &TonkState) -> Result<dialog_repository::Branch, RepositoryError> {
    let library = shipped(library::SPACE).await?.edition;
    let name = format!(
        "tonk-library-{}",
        library.version.trim_start_matches("seed:")
    );
    let branch = scratch(tonk, &name).await?;
    if branch.revision().is_some() {
        return Ok(branch);
    }
    let says = space_says(tonk, &library).await?;
    // Two components are installed at once: the later one finds it written.
    let written = branch
        .transact(|transaction| {
            std::future::ready(Ok::<_, dialog_repository::CommitError>(
                transaction.assert(Stored(says.facts.clone())),
            ))
        })
        .perform(&tonk.operator)
        .await;
    written.map_err(|error| RepositoryError::Internal(error.to_string()))?;
    Ok(branch)
}

/// What a space's `library` says, [read](says) once and kept while this worker
/// runs: it is the same for every space, and reading it is most of the time it
/// takes to make one. Whoever asks while it is being read waits for that
/// reading.
async fn space_says(tonk: &TonkState, library: &library::Edition) -> Result<Says, RepositoryError> {
    static READ: tokio::sync::Mutex<Option<(String, Says)>> = tokio::sync::Mutex::const_new(None);
    let version = &library.version;
    let mut kept = READ.lock().await;
    if let Some((of, says)) = &*kept
        && of == version
    {
        return Ok(says.clone());
    }
    let says = edition_says(tonk, library::SPACE, library).await?;
    *kept = Some((version.clone(), says.clone()));
    Ok(says)
}

/// Run `space/prepare`: read what a space starts with, before one is made.
#[dialog_capability::provider]
impl dialog_capability::Provider<tonk_schema::command::PrepareSpace> for crate::router::CommandEnv {
    async fn execute(&self, _command: tonk_schema::command::PrepareSpace) -> Outcome {
        let failed =
            |error: RepositoryError| Failure::new(format!("couldn't read the library: {error}"));
        let library = shipped(library::SPACE).await.map_err(failed)?.edition;
        let tonk = self.state().read().await;
        space_says(&tonk, &library).await.map_err(failed)?;
        Done::nothing()
    }
}

/// What installing `library`, fetched from `source`, writes. A component is
/// read after the space's library, whose definitions it relies on, and what
/// that says too is the space's: taking the component back leaves it.
async fn install_claims_for(
    tonk: &TonkState,
    source: &str,
    library: &library::Edition,
) -> Result<Says, RepositoryError> {
    if source == library::SPACE {
        return space_says(tonk, library).await;
    }
    if !library::is_component_url(source) {
        return edition_says(tonk, source, library).await;
    }
    if let Some(made) = library.made() {
        return Ok(made);
    }
    let text = library_text(source, library).await?;
    says_over(tonk, &space_library(tonk).await?, &text).await
}

/// What `library`, from `source`, says on its own: what the build read off
/// it, or, where that is another text than this one, what is read off it now.
async fn edition_says(
    tonk: &TonkState,
    source: &str,
    library: &library::Edition,
) -> Result<Says, RepositoryError> {
    match library.made() {
        Some(made) => Ok(made),
        None => says(tonk, &library_text(source, library).await?).await,
    }
}

async fn library_text(
    source: &str,
    library: &library::Edition,
) -> Result<std::sync::Arc<str>, RepositoryError> {
    let text = library.text(source).await;
    text.map_err(|error| RepositoryError::Internal(error.to_string()))
}

/// Read every complete installation whose provenance is the exact shipped
/// profile-library source. Installations from other sources are deliberately
/// invisible to this operation and are never retired by it.
async fn profile_library_installations(
    tonk: &TonkState,
    session: &dialog_reactor::BranchSession,
) -> Result<Vec<ProfileInstallation>, RepositoryError> {
    use dialog_query::{Output as _, Query, Term};

    let installed: Vec<tonk_schema::SeedInstalled> = session
        .handle()
        .query()
        .select(Query::<tonk_schema::SeedInstalled> {
            this: Term::var("this"),
            prior: Term::var("prior"),
            version: Term::var("version"),
        })
        .perform(&tonk.operator)
        .try_vec()
        .await
        .map_err(|error| {
            RepositoryError::Internal(format!("read profile install records: {error:?}"))
        })?;

    let mut profile = Vec::new();
    for record in installed {
        let available: Vec<tonk_schema::SeedAvailable> = session
            .handle()
            .query()
            .select(Query::<tonk_schema::SeedAvailable> {
                this: Term::from(record.this.clone()),
                source: Term::var("source"),
                replaces: Term::var("replaces"),
            })
            .perform(&tonk.operator)
            .try_vec()
            .await
            .map_err(|error| {
                RepositoryError::Internal(format!(
                    "read source for profile install {}: {error:?}",
                    record.this
                ))
            })?;
        profile.extend(
            available
                .into_iter()
                .filter(|available| available.source.0 == library::PROFILE)
                .map(|available| ProfileInstallation {
                    available,
                    installed: record.clone(),
                }),
        );
    }
    Ok(profile)
}

/// Whether the branch still holds everything `installation` wrote on it. An
/// install that can't be read, or that wrote nothing, doesn't stand.
async fn install_stands(
    tonk: &TonkState,
    session: &dialog_reactor::BranchSession,
    installation: &ProfileInstallation,
) -> Result<bool, RepositoryError> {
    let version = &installation.installed.version.0;
    let Ok(wrote) = assertions_at_version(tonk, session, version).await else {
        return Ok(false);
    };
    let facts: Vec<Fact> = wrote
        .into_iter()
        .map(|claim| Fact {
            the: claim.the,
            of: claim.of,
            is: claim.is,
        })
        .collect();
    Ok(!facts.is_empty() && facts_are_current(tonk, session, &facts).await?)
}

/// Whether the branch holds every one of `facts`. Something a person wrote
/// beside one of them is theirs, and no matter here.
async fn facts_are_current(
    tonk: &TonkState,
    session: &dialog_reactor::BranchSession,
    facts: &[Fact],
) -> Result<bool, RepositoryError> {
    use dialog_corpus::Selector;
    use futures_util::StreamExt as _;

    let mut expected: HashMap<_, Vec<_>> = HashMap::new();
    for fact in facts {
        let cell = (fact.of.clone(), fact.the.clone());
        expected.entry(cell).or_default().push(&fact.is);
    }
    let failed = |error: &dyn std::fmt::Debug| {
        RepositoryError::Internal(format!("check the installed library: {error:?}"))
    };
    for ((of, the), expected) in expected {
        let claims = session.handle().claims();
        let found = claims.select(Selector::new().the(the).of(of));
        let found = found.perform(&tonk.operator).await;
        let found = found.map_err(|error| failed(&error))?;
        tokio::pin!(found);
        let mut values = Vec::new();
        while let Some(found) = found.next().await {
            let found = found.map_err(|error| failed(&error))?.to_owned();
            values.push(found.map_err(|error| failed(&error))?.is);
        }
        if !expected.iter().all(|value| values.contains(value)) {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Detect an unrecorded legacy profile library by one stable system identity.
/// A clean profile contains its self/account bookkeeping but no `tonk:space`
/// definition until the profile library is installed.
async fn has_legacy_profile_library(
    tonk: &TonkState,
    session: &dialog_reactor::BranchSession,
) -> Result<bool, RepositoryError> {
    use dialog_corpus::Selector;
    use futures_util::StreamExt as _;

    let entity = "tonk:space"
        .parse()
        .map_err(|error| RepositoryError::Internal(format!("profile identity: {error}")))?;
    let stream = session
        .handle()
        .claims()
        .select(Selector::new().of(entity))
        .perform(&tonk.operator)
        .await
        .map_err(|error| RepositoryError::Internal(format!("check legacy profile: {error}")))?;
    tokio::pin!(stream);
    Ok(stream.next().await.is_some())
}

fn raw_seed_metadata(installation: &ProfileInstallation) -> Vec<super::claim::RawClaim> {
    use dialog_corpus::Statement as _;

    let mut changes = dialog_corpus::Changes::new();
    installation.available.clone().assert(&mut changes);
    installation.installed.clone().assert(&mut changes);
    changes
        .into_instructions()
        .into_iter()
        .map(|instruction| {
            let artifact = match instruction {
                dialog_corpus::Instruction::Assert(artifact, _)
                | dialog_corpus::Instruction::AssertThrough(artifact, _)
                | dialog_corpus::Instruction::Retract(artifact) => artifact,
            };
            super::claim::RawClaim {
                the: artifact.the,
                of: artifact.of,
                is: artifact.is,
                policy: dialog_corpus::Cardinality::Many,
            }
        })
        .collect()
}

fn seeds_of(installations: &[ProfileInstallation]) -> Vec<dialog_corpus::Entity> {
    let installed = installations.iter();
    installed.map(|at| at.installed.this.clone()).collect()
}

/// What the next install of the profile's library takes back.
struct Withdrawn {
    /// The library that runs, if one is recorded.
    running: Option<String>,
    /// Everything the recorded installs wrote, and their records.
    retract: Vec<super::claim::RawClaim>,
    /// Whether every recorded install could be read.
    complete: bool,
}

async fn current_profile_library_retractions(
    tonk: &TonkState,
    session: &dialog_reactor::BranchSession,
    installations: &[ProfileInstallation],
) -> Result<Withdrawn, RepositoryError> {
    let mut withdrawn = Withdrawn {
        running: installations
            .first()
            .map(|installation| installation.installed.this.to_string()),
        retract: Vec::new(),
        complete: true,
    };
    for installation in installations {
        match assertions_at_version(tonk, session, &installation.installed.version.0).await {
            Ok(assertions) => withdrawn.retract.extend(assertions),
            Err(error) => {
                withdrawn.complete = false;
                log!(
                    "profile library {} has unusable provenance: {error}",
                    installation.installed.this
                );
            }
        }
        withdrawn.retract.extend(raw_seed_metadata(installation));
        let numbers = live_numbers(tonk, session, &installation.installed.this).await?;
        withdrawn.retract.extend(numbers);
    }
    Ok(withdrawn)
}

/// Install the supplied profile library whatever stands, withdrawing only
/// claims attributable to earlier installs from the exact profile source.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) async fn reconcile_profile_library_from(
    tonk: &TonkState,
    library: String,
) -> Result<ProfileLibraryOutcome, RepositoryError> {
    let prepared = PreparedProfileLibrary::new(Offer::of(library).asked());
    reconcile_prepared_profile_library(tonk, prepared).await
}

/// Development-only asset update boundary used by hot swap. The supplied
/// document becomes the worker's acquired input before it is reconciled, so a
/// later account sweep cannot restore bytes cached before the edit.
#[wasm_compat]
pub(super) async fn update_profile_library(
    State(state): State<AppState>,
    body: Bytes,
) -> Result<Json<serde_json::Value>, TonkWorkerError> {
    if !cfg!(debug_assertions) {
        return Err(TonkWorkerError::NotFound(
            "profile library development update is unavailable".to_owned(),
        ));
    }
    let library = String::from_utf8(body.to_vec()).map_err(|error| {
        TonkWorkerError::Router(format!("profile library is not UTF-8: {error}"))
    })?;
    let library = library::text(&library).await?;
    let tonk = state.read().await;
    let prepared = tonk
        .profile_library
        .replace_input(&tonk, &library)
        .await
        .map_err(|error| TonkWorkerError::Internal(error.to_string()))?;
    let outcome = reconcile_prepared_profile_library(&tonk, prepared)
        .await
        .map_err(|error| TonkWorkerError::Internal(error.to_string()))?;
    let (status, deferred_cleanup) = match outcome {
        ProfileLibraryOutcome::Unchanged => ("unchanged", false),
        ProfileLibraryOutcome::Installed => ("installed", false),
        ProfileLibraryOutcome::Repaired { deferred_cleanup } => ("repaired", deferred_cleanup),
    };
    Ok(Json(serde_json::json!({
        "status": status,
        "deferredCleanup": deferred_cleanup,
    })))
}

async fn reconcile_prepared_profile_library(
    tonk: &TonkState,
    prepared: PreparedProfileLibrary,
) -> Result<ProfileLibraryOutcome, RepositoryError> {
    let target = prepared.target.clone();
    // Onto the ACTIVE branch. Every branch carries its own copy of the
    // library: a branch signed out onto, or added for another account,
    // starts empty and renders nothing until it is seeded.
    let branch = tonk.reactor.profile_repository();
    let branch = branch.branch(&tonk.active_branch);
    // The commits below go through the session's handle, not the reactor's
    // commit, so a branch an earlier release wrote is moved here. The move
    // puts the library in and records it, so it comes before what asks which
    // one is installed.
    super::query::move_once(tonk, branch)
        .await
        .map_err(|error| {
            RepositoryError::Internal(format!("migrate the profile's branch: {error}"))
        })?;
    let session = branch.acquire(&tonk.operator).await.map_err(|error| {
        RepositoryError::Internal(format!("open profile branch for reconciliation: {error}"))
    })?;
    let revision = session.handle().revision();
    let profile = tonk.profile.did().to_string();
    if tonk.profile_library.contains(&profile, &target, &revision) {
        return Ok(ProfileLibraryOutcome::Unchanged);
    }

    let installations = profile_library_installations(tonk, &session).await?;
    if installations.len() == 1
        && installations[0].installed.this.to_string() == target
        && install_stands(tonk, &session, &installations[0]).await?
    {
        tonk.profile_library.store(profile, target, revision);
        return Ok(ProfileLibraryOutcome::Unchanged);
    }

    // A later library stays, and is asked again at the next sweep, so that a
    // page opened since is told as well.
    let offered = (library::PROFILE, &prepared.library);
    let admitted = async |installed: Vec<dialog_corpus::Entity>| {
        admitted(tonk, &session, offered, &installed, None).await
    };
    if !admitted(seeds_of(&installations)).await?.0 {
        return Ok(ProfileLibraryOutcome::Unchanged);
    }

    let install = prepared.says(tonk).await?;
    let legacy = installations.is_empty() && has_legacy_profile_library(tonk, &session).await?;
    let _committing = session.transactor().lock().await;
    let mut attempt = 0;
    let (revision, complete_provenance) = loop {
        // Another writer can have installed one meanwhile.
        let standing = profile_library_installations(tonk, &session).await?;
        let (admitted, made) = admitted(seeds_of(&standing)).await?;
        if !admitted {
            return Ok(ProfileLibraryOutcome::Unchanged);
        }
        let current = current_profile_library_retractions(tonk, &session, &standing).await?;
        let beside = given_way(tonk, &session, library::PROFILE, install).await?;
        let prior = current.running.unwrap_or_else(|| SEED_NONE.to_owned());
        let record = |minted: &dialog_corpus::history::Version| {
            installs::record(&target, library::PROFILE, &prior, made, minted)
        };
        match stage_reinstall(
            tonk,
            &session,
            &current.retract,
            install,
            &beside,
            &record,
            &[],
        )
        .await
        {
            Ok(revision) => break (revision, current.complete),
            Err(error) => {
                retry_after_race(tonk, "profile", &session, &mut attempt, error).await?;
            }
        }
    };
    session.poll(&tonk.operator).await;
    tonk.profile_library.store(profile, target, Some(revision));

    Ok(if installations.is_empty() && !legacy {
        ProfileLibraryOutcome::Installed
    } else {
        ProfileLibraryOutcome::Repaired {
            deferred_cleanup: legacy || !complete_provenance,
        }
    })
}

/// Load a repository by name and return its [`RepositoryInfo`].
///
/// Handler for `GET /api/repository/{repo}`. 404s when the
/// repository can't be loaded.
#[wasm_compat]
pub async fn get_repository(
    State(state): State<AppState>,
    Path(name): Path<String>,
) -> Result<Json<RepositoryInfo>, TonkWorkerError> {
    if super::names_profile(&state, &name).await {
        return get_profile_repository(State(state)).await;
    }
    log!("GET /api/repository/{}", name);

    // A clone, not a guard: a first-use mount can pull over the network.
    let tonk = state.read().await.clone();

    // First use of a directory-listed space this device has not
    // replicated mounts it on demand — same lazy adoption the query
    // route performs, so a second device can address a space straight
    // from the synced account directory. A no-op for mounted repos.
    // The outcome rides the not-found error: a swallowed mount failure
    // turns an explainable miss into a bare 404.
    let mount = match super::adopt::ensure_space_mounted(&tonk, &name).await {
        Ok(true) => {
            super::adopt::schedule_seed_upgrade(&tonk, state.clone(), &name).await;
            None
        }
        Ok(false) => Some("the account directory holds no mountable record for it".to_string()),
        Err(error) => {
            log!("on-demand mount of '{}' failed: {error}", name);
            Some(format!(
                "mounting it from the account directory failed: {error}"
            ))
        }
    };
    let repository = tonk
        .profile
        .space(&name)
        .load()
        .perform(&tonk.operator)
        .await
        .map_err(|e| {
            let mount = mount
                .as_deref()
                .map(|note| format!(" ({note})"))
                .unwrap_or_default();
            TonkWorkerError::NotFound(format!("Repository '{}' not found{}: {}", name, mount, e))
        })?;

    let info = build_repository_info(&tonk, &name, &repository).await;
    Ok(Json(info))
}

/// Return [`RepositoryInfo`] for the profile-as-repository.
///
/// Handler for `GET /api/repository/profile:tonk`. The profile lives
/// outside the named-repo namespace, so it has its own route.
/// Mirrors the data the `info.profile` field of
/// `GET /api/profile` carries — exposed separately so the UI can
/// `.refetch()` just the profile-as-repository view after
/// branch-level operations without re-fetching the full profile
/// payload (with its replica list).
#[wasm_compat]
pub async fn get_profile_repository(
    State(state): State<AppState>,
) -> Result<Json<RepositoryInfo>, TonkWorkerError> {
    log!("GET /api/repository/profile:tonk");

    let tonk = state.read().await;
    let repository = tonk
        .reactor
        .profile_repository()
        .acquire(&tonk.operator)
        .await
        .map_err(|e| {
            TonkWorkerError::Internal(format!("Failed to acquire profile repository: {e}"))
        })?
        .repository();
    let info = build_repository_info(&tonk, &tonk.profile_name, &repository).await;
    Ok(Json(info))
}

/// The branch a repository's own `tonk/repository` name is seeded onto.
/// Spaces have a single content branch (`main`); the first install writes
/// the name there (see `repository_name_claims`).
pub(super) const CONTENT_BRANCH: &str = "main";

/// Read a repository's display label from its own `tonk/repository`
/// concept on its content branch, keyed by the subject DID.
///
/// This is the single source of truth for the name: it lives with the
/// repository and syncs across devices, so a rename on any device is
/// visible everywhere the content branch syncs. Falls back to the
/// routing `key` when the content branch can't be opened or carries no
/// name yet (a freshly created repo before its name is seeded).
async fn repository_label<'a, R>(
    tonk: &'a TonkState,
    repository: &'a Repository<R>,
    key: &'a str,
) -> String
where
    R: Principal + Clone,
{
    repository_display_name(tonk, repository, key)
        .await
        .unwrap_or_else(|| key.to_string())
}

/// Read the repository-authored display name without inventing a routing-key
/// fallback. Account-directory reconciliation uses absence to mean "content
/// has not hydrated far enough yet" and retries after later pulls.
pub(super) async fn repository_display_name<R>(
    tonk: &TonkState,
    repository: &Repository<R>,
    key: &str,
) -> Option<String>
where
    R: Principal + Clone,
{
    let content = match repository
        .branch(CONTENT_BRANCH)
        .open()
        .perform(&tonk.operator)
        .await
    {
        Ok(content) => content,
        Err(e) => {
            log!(
                "No '{}' branch for repository '{}' label: {}",
                CONTENT_BRANCH,
                key,
                e
            );
            return None;
        }
    };

    match content
        .query()
        .select(Query::<RepositoryName> {
            this: Term::from(repository.did().this()),
            name: Term::var("name"),
        })
        .perform(&tonk.operator)
        .try_vec()
        .await
    {
        Ok(rows) => rows.into_iter().next().map(|row| row.name.0),
        Err(e) => {
            log!("tonk/repository label query failed for '{}': {:?}", key, e);
            None
        }
    }
}

/// Whether the content of the space `key` ever got to this device: it brings
/// the space's own name. One that an earlier release wrote is not here for
/// this one before it is moved: nothing of it is shown until then.
pub(super) async fn has_arrived(tonk: &TonkState, key: &str) -> bool {
    let content = tonk.reactor.repository(key).branch(CONTENT_BRANCH);
    if let Ok(session) = content.acquire(&tonk.operator).await
        && (session.state.waiting().is_some()
            || content
                .migration_pending(&tonk.operator)
                .await
                .unwrap_or(false))
    {
        return false;
    }
    match tonk.profile.space(key).load().perform(&tonk.operator).await {
        Ok(repository) => repository_display_name(tonk, &repository, key)
            .await
            .is_some(),
        Err(_) => false,
    }
}

/// Construct [`RepositoryInfo`] for an open repository by
/// reading the schema concepts off its `meta` branch.
///
/// The meta branch is the source of truth for which branches and
/// remotes belong to the repository. Opening the repository's
/// meta branch, running four queries, and joining the results
/// gives the full picture without having to probe individual
/// dialog-repository objects.
///
/// What each query finds:
///
/// - **Branches (all)** — every `Branch` concept on the meta
///   branch, local *and* remote-side. Grouped by `origin`:
///   origin == replica means local; origin == remote means
///   remote-side (used later to resolve upstream references to
///   a `(remote_name, branch_name)` pair).
/// - **Remotes (on replica)** — `Remote` concepts scoped to
///   this replica.
/// - **Tracking branches (on replica)** — `TrackingBranch`
///   concepts that link local branches to their upstream remote
///   branches.
/// - **Roster** — `Membership` rows (who belongs), joined with
///   `MemberName` (published display names) and `InvitedVia` →
///   `Invitation` (who invited whom), assembled into `members`.
///   These are read from the *content* branch, not meta: the roster
///   lives there so it syncs across replicas.
///
/// Revisions still come from the dialog layer: for each local
/// branch, we open it and read `.revision()`. That's a handful
/// of sequential I/O calls but they're quick and the data
/// doesn't live in meta.
///
/// Repositories that predate the meta-branch writes show up as
/// empty here (no branches or remotes). That's fine — the
/// `subject` / `operator` / `profile` fields still surface, and
/// the UI can tell the repo is unpopulated.
pub(super) async fn build_repository_info<R>(
    tonk: &TonkState,
    key: &str,
    repository: &Repository<R>,
) -> RepositoryInfo
where
    R: Principal + Clone,
{
    let meta = match repository
        .branch(META_BRANCH)
        .open()
        .perform(&tonk.operator)
        .await
    {
        Ok(meta) => meta,
        Err(e) => {
            log!("No meta branch for repository '{}': {}", key, e);
            return RepositoryInfo {
                name: key.to_string(),
                label: key.to_string(),
                subject: repository.did(),
                operator: tonk.operator.did(),
                profile: tonk.profile.did(),
                branch: HashMap::new(),
                remote: HashMap::new(),
                members: Vec::new(),
            };
        }
    };

    // Derive the replica entity from `(profile, subject)` — the same
    // hash `create_repository` used. Used below to scope the remote and
    // tracking-branch queries on the meta branch.
    let replica = Replica::new(tonk.profile.did(), repository.did());
    let replica_entity = replica.this().clone();

    // Read the display label from the repository's own `tonk/repository`
    // concept on its content branch, keyed by the subject DID. The name
    // lives with the repository (not in the profile's replica index), so
    // it stays current on every device that syncs the content branch.
    // Falls back to the routing `key` when no name has been seeded yet.
    #[cfg(test)]
    assert!(
        !tonk
            .reject_admission_content_reads
            .load(std::sync::atomic::Ordering::Relaxed),
        "unexpected content projection during admission",
    );
    let label = repository_label(tonk, repository, key).await;

    // Pull every branch on the meta branch, local and remote.
    // Keyed by entity so the upstream-resolution step can look
    // up any branch by its hash.
    let all_branches: Vec<MetaBranch> = match meta
        .query()
        .select(Query::<MetaBranch> {
            this: Term::var("this"),
            name: Term::var("name"),
            replica: Term::var("replica"),
        })
        .perform(&tonk.operator)
        .try_vec()
        .await
    {
        Ok(rows) => rows,
        Err(e) => {
            log!("Branch query on meta failed for '{}': {:?}", key, e);
            Vec::new()
        }
    };
    let branches_by_entity: HashMap<_, _> = all_branches
        .iter()
        .map(|b| (b.this.clone(), b.clone()))
        .collect();

    // Pull remotes on this replica. Keyed by entity for the
    // same reason as branches — a tracking branch's upstream
    // points at a remote-side `Branch`, whose `origin` is a
    // `Remote.this`, and we want to go from that entity back to
    // the remote's name.
    let remote_concepts: Vec<Remote> = match meta
        .query()
        .select(Query::<Remote> {
            this: Term::var("this"),
            name: Term::var("name"),
            origin: Term::from(replica_entity.clone()),
            subject: Term::var("subject"),
            address: Term::var("address"),
        })
        .perform(&tonk.operator)
        .try_vec()
        .await
    {
        Ok(rows) => rows,
        Err(e) => {
            log!("Remote query on meta failed for '{}': {:?}", key, e);
            Vec::new()
        }
    };
    let remotes_by_entity: HashMap<_, _> = remote_concepts
        .iter()
        .map(|r| (r.this.clone(), r.clone()))
        .collect();
    let remote_executions: Vec<RemoteExecution> = match meta
        .query()
        .select(Query::<RemoteExecution> {
            this: Term::var("this"),
            revocation_url: Term::var("revocation_url"),
        })
        .perform(&tonk.operator)
        .try_vec()
        .await
    {
        Ok(rows) => rows,
        Err(e) => {
            log!(
                "Remote-execution query on meta failed for '{}': {:?}",
                key,
                e
            );
            Vec::new()
        }
    };
    let execution_by_remote: HashMap<_, _> = remote_executions
        .into_iter()
        .filter_map(|execution| {
            Url::parse(&execution.revocation_url.0)
                .ok()
                .map(|url| (execution.this, url))
        })
        .collect();

    // Pull every tracking link on this replica. Keyed by the
    // local branch's entity so the branch-assembly step below
    // can find "does this branch track something?" in O(1).
    let tracking: Vec<TrackingBranch> = match meta
        .query()
        .select(Query::<TrackingBranch> {
            this: Term::var("this"),
            upstream: Term::var("upstream"),
            replica: Term::from(replica_entity.clone()),
        })
        .perform(&tonk.operator)
        .try_vec()
        .await
    {
        Ok(rows) => rows,
        Err(e) => {
            log!(
                "Tracking-branch query on meta failed for '{}': {:?}",
                key,
                e
            );
            Vec::new()
        }
    };
    let tracking_by_local: HashMap<_, _> = tracking
        .into_iter()
        .map(|t| (t.this.clone(), t.upstream))
        .collect();

    // Assemble the branch map. Iterate local branches only
    // (those whose origin is the replica), skipping any entity
    // that is also a `Remote` — `Query<Branch>` matches on the
    // `origin` + `name` attribute pair, which `Remote` shares
    // (`Remote` has the same pair plus `subject` + `address`),
    // so remote entities turn up as spurious branch hits. For
    // each real local branch, resolve its upstream (if any) by
    // looking up the tracked `Branch` entity, then the remote
    // that branch belongs to.
    let mut branches = HashMap::new();
    for branch in &all_branches {
        if branch.replica.0 != replica_entity {
            continue;
        }
        if remotes_by_entity.contains_key(&branch.this) {
            continue;
        }
        let upstream = tracking_by_local.get(&branch.this).and_then(|upstream| {
            let tracked_branch = branches_by_entity.get(&upstream.0)?;
            let remote = remotes_by_entity.get(&tracked_branch.replica.0)?;
            Some(UpstreamConfiguration::new(
                remote.name.0.clone(),
                tracked_branch.name.0.clone(),
            ))
        });

        let revision = match repository
            .branch(branch.name.0.as_str())
            .open()
            .perform(&tonk.operator)
            .await
        {
            Ok(opened) => opened.revision(),
            Err(e) => {
                log!(
                    "Failed to open branch '{}' of '{}' for revision: {}",
                    branch.name.0,
                    key,
                    e
                );
                None
            }
        };

        branches.insert(
            branch.name.0.clone(),
            BranchConfiguration { upstream, revision },
        );
    }

    // Assemble the remote map. Every remote concept scoped to
    // this replica becomes a `RemoteConfiguration`. The address
    // field comes back decoded from its dag-cbor bytes. The
    // `subject` field stays `None` when no subject override was
    // recorded — see `RemoteConfiguration.subject`'s "`None`
    // means same as local repo" convention.
    let mut remotes = HashMap::new();
    for remote in &remote_concepts {
        let address = match remote.address.decode() {
            Ok(address) => address,
            Err(e) => {
                log!(
                    "Failed to decode address for remote '{}' of '{}': {:?}",
                    remote.name.0,
                    key,
                    e
                );
                continue;
            }
        };
        // Emit `subject` only when it differs from the local
        // repo's own DID; matches the write-side convention
        // (see `RemoteConfiguration.subject`). If the stored
        // value isn't a parseable `Did` for some reason we
        // drop the field rather than fail the whole response.
        let subject = match remote.subject.0.to_string().parse::<Did>() {
            Ok(did) if did != repository.did() => Some(did),
            _ => None,
        };
        remotes.insert(
            remote.name.0.clone(),
            RemoteConfiguration {
                address,
                subject,
                revocation_url: execution_by_remote.get(&remote.this).cloned(),
            },
        );
    }

    // Pull the roster from the content branch — it lives there (not on
    // meta) so it syncs across replicas. If the content branch can't be
    // opened, leave the roster empty, consistent with the per-query
    // log-and-empty-vec fallbacks below.
    let (memberships, member_names, invited_via, invitations) = match repository
        .branch(CONTENT_BRANCH)
        .open()
        .perform(&tonk.operator)
        .await
    {
        Ok(content) => {
            // `Membership` is the spine — one row per member;
            // `MemberName`, `InvitedVia`, and `Invitation` are joined in
            // below to attach the display name and inviter provenance.
            let memberships: Vec<Membership> = match content
                .query()
                .select(Query::<Membership> {
                    this: Term::var("this"),
                    subject: Term::from(repository.did().this()),
                    member: Term::var("member"),
                })
                .perform(&tonk.operator)
                .try_vec()
                .await
            {
                Ok(rows) => rows,
                Err(e) => {
                    log!("Membership query on content failed for '{}': {:?}", key, e);
                    Vec::new()
                }
            };
            // `MemberName`/`InvitedVia` carry no subject; they are scoped
            // implicitly by the join below on the membership entity, which
            // the subject-scoped `Membership` query already filtered.
            let member_names: Vec<MemberName> = match content
                .query()
                .select(Query::<MemberName> {
                    this: Term::var("this"),
                    name: Term::var("name"),
                })
                .perform(&tonk.operator)
                .try_vec()
                .await
            {
                Ok(rows) => rows,
                Err(e) => {
                    log!("MemberName query on content failed for '{}': {:?}", key, e);
                    Vec::new()
                }
            };
            let invited_via: Vec<InvitedVia> = match content
                .query()
                .select(Query::<InvitedVia> {
                    this: Term::var("this"),
                    invitation: Term::var("invitation"),
                })
                .perform(&tonk.operator)
                .try_vec()
                .await
            {
                Ok(rows) => rows,
                Err(e) => {
                    log!("InvitedVia query on content failed for '{}': {:?}", key, e);
                    Vec::new()
                }
            };
            let invitations: Vec<Invitation> = match content
                .query()
                .select(Query::<Invitation> {
                    this: Term::var("this"),
                    subject: Term::from(repository.did().this()),
                    inviter: Term::var("inviter"),
                    audience: Term::var("audience"),
                })
                .perform(&tonk.operator)
                .try_vec()
                .await
            {
                Ok(rows) => rows,
                Err(e) => {
                    log!("Invitation query on content failed for '{}': {:?}", key, e);
                    Vec::new()
                }
            };
            (memberships, member_names, invited_via, invitations)
        }
        Err(e) => {
            log!("No content branch for repository '{}' roster: {}", key, e);
            (Vec::new(), Vec::new(), Vec::new(), Vec::new())
        }
    };

    // membership entity -> display name
    let names_by_membership: HashMap<_, _> = member_names
        .iter()
        .map(|n| (n.this.clone(), n.name.0.clone()))
        .collect();
    // invitation entity -> inviter did:key
    let inviter_by_invitation: HashMap<_, _> = invitations
        .iter()
        .map(|i| (i.this.clone(), i.inviter.0.to_string()))
        .collect();
    // membership entity -> inviter did:key, via the provenance stamp
    let inviter_by_membership: HashMap<_, _> = invited_via
        .iter()
        .filter_map(|v| {
            inviter_by_invitation
                .get(&v.invitation.0)
                .map(|inviter| (v.this.clone(), inviter.clone()))
        })
        .collect();

    let self_entity = crate::router::account::member_did(tonk)
        .await
        .ok()
        .map(|member| member.this());
    let mut members: Vec<MemberInfo> = memberships
        .iter()
        .map(|m| MemberInfo {
            did: m.member.0.to_string(),
            name: names_by_membership.get(&m.this).cloned(),
            is_self: self_entity.as_ref() == Some(&m.member.0),
            invited_by: inviter_by_membership.get(&m.this).cloned(),
        })
        .collect();
    // Deterministic order: self first, then named members
    // alphabetically, unnamed last, did as the stable tiebreak.
    members.sort_by(|a, b| {
        b.is_self
            .cmp(&a.is_self)
            .then_with(|| a.name.is_none().cmp(&b.name.is_none()))
            .then_with(|| a.name.cmp(&b.name))
            .then_with(|| a.did.cmp(&b.did))
    });

    RepositoryInfo {
        name: key.to_string(),
        label,
        subject: repository.did(),
        operator: tonk.operator.did(),
        profile: tonk.profile.did(),
        branch: branches,
        remote: remotes,
        members,
    }
}

/// Idempotently ensure an existing repository carries the remotes and
/// branch upstreams named in `configuration`.
///
/// The dialog-layer mutations are probed before they run — a remote
/// is created only when [`load`](dialog_repository) reports it
/// missing, and an upstream is set only when the branch isn't already
/// tracking it — because `create` errors on a duplicate remote and
/// `set_upstream` would otherwise reset the branch's sync divergence
/// base. The meta-branch concept assertions are content-addressed, so
/// they're re-asserted unconditionally (a no-op when already present).
///
/// Generic over the credential type for the same reason as
/// [`record_repository_meta`]: the operator/profile authority signs
/// the commits, not the repository credential.
pub(super) async fn ensure_remote_config<C>(
    tonk: &TonkState,
    repository: &Repository<C>,
    name: &str,
    configuration: &RepositoryConfiguration,
) -> Result<RepositoryConfiguration, RepositoryError>
where
    C: Principal + Clone,
{
    // What actually took effect: existing remotes are preserved rather
    // than rewritten, so the caller must mirror THIS into the account
    // directory, not the request.
    let _admission_mutation = tonk.admission.mutation(repository.did().as_str());
    let mut effective = configuration.clone();
    if configuration.remote.is_empty() && configuration.branch.is_empty() {
        return Ok(effective);
    }

    let meta = repository
        .branch(META_BRANCH)
        .open()
        .perform(&tonk.operator)
        .await
        .map_err(|e| RepositoryError::Internal(format!("Failed to open meta branch: {}", e)))?;
    migrate_meta(&meta, repository.did().repo_key(), tonk).await;

    let replica = Replica::new(tonk.profile.did(), repository.did());
    let mut transaction = StagedChanges::default().assert(replica.clone());

    // Ensure each configured remote exists at the dialog layer, then
    // mirror it on the meta branch. A remote that already exists is
    // loaded rather than recreated — `create` errors on a duplicate.
    let mut remotes: HashMap<String, Remote> = HashMap::with_capacity(configuration.remote.len());
    let mut recorded: HashMap<String, super::remotes::RecordedRemote> =
        HashMap::with_capacity(configuration.remote.len());
    for (remote_name, remote_config) in &configuration.remote {
        let subject = remote_config
            .subject
            .clone()
            .unwrap_or_else(|| repository.did());

        // What the meta mirror should describe. An existing remote is left
        // alone at the dialog layer, so the mirror has to follow the remote
        // that is really there and not the one the request asked for —
        // otherwise a caller that names a remote only to reach the
        // `revocationUrl` beside it (the share prompt's relay repair) would
        // silently rewrite its address to whatever origin that caller
        // happened to be served from.
        let (subject, address) =
            match super::remotes::find(repository, remote_name.as_str(), &tonk.operator)
                .await
                .map_err(|e| RepositoryError::Internal(e.to_string()))?
            {
                Some(existing) => {
                    log!("Remote '{}' already present; left as-is", remote_name);
                    (existing.subject, existing.address)
                }
                None => {
                    super::remotes::RecordedRemote {
                        subject: subject.clone(),
                        address: remote_config.address.clone(),
                    }
                    .connect(&tonk.operator)
                    .await
                    .map_err(|e| {
                        RepositoryError::Internal(format!(
                            "Failed to create remote '{}': {}",
                            remote_name, e
                        ))
                    })?;
                    log!("Remote '{}' created", remote_name);
                    (subject, remote_config.address.clone())
                }
            };
        recorded.insert(
            remote_name.clone(),
            super::remotes::RecordedRemote {
                subject: subject.clone(),
                address: address.clone(),
            },
        );

        if let Some(effective_remote) = effective.remote.get_mut(remote_name) {
            effective_remote.address = address.clone();
            effective_remote.subject = Some(subject.clone());
        }
        let concept = replica.remote(remote_name.as_str(), subject, &address);
        transaction = transaction.assert(concept.clone());
        if let Some(revocation_url) = &remote_config.revocation_url {
            transaction =
                transaction.assert(RemoteExecution::new(&concept, revocation_url.as_str()));
        }
        remotes.insert(remote_name.clone(), concept);
    }

    // Wire each configured branch's upstream. The branch is opened
    // (created on first open if absent), its upstream set only when it
    // isn't already tracking the requested remote branch, and the
    // tracking link mirrored on the meta branch.
    for (branch_name, settings) in &configuration.branch {
        let Some(upstream) = &settings.upstream else {
            continue;
        };

        let branch = repository
            .branch(branch_name.as_str())
            .open()
            .perform(&tonk.operator)
            .await
            .map_err(|e| {
                RepositoryError::Internal(format!("Failed to open branch '{}': {}", branch_name, e))
            })?;

        // The upstream's remote must be one named in this request —
        // mirrors the create path, where an upstream can only
        // reference a remote in the same configuration.
        let concept = remotes.get(&upstream.remote).ok_or_else(|| {
            RepositoryError::InvalidConfiguration(format!(
                "Upstream for branch '{}' references remote '{}', which is not in the request",
                branch_name, upstream.remote
            ))
        })?;

        let configured = recorded.get(&upstream.remote).ok_or_else(|| {
            RepositoryError::InvalidConfiguration(format!(
                "Upstream for branch '{}' references remote '{}', which is not in the request",
                branch_name, upstream.remote
            ))
        })?;
        let already_tracking = branch.pulls().iter().any(|tracking| {
            matches!(tracking, Upstream::Remote { remote, branch: tracked, .. }
                if configured.is(remote) && *tracked == upstream.branch)
        });

        if already_tracking {
            log!(
                "Branch '{}' already tracks {}/{}; left as-is",
                branch_name,
                upstream.remote,
                upstream.branch
            );
        } else {
            let remote = configured.connect(&tonk.operator).await.map_err(|e| {
                RepositoryError::Internal(format!(
                    "Failed to load remote '{}' for upstream: {}",
                    upstream.remote, e
                ))
            })?;
            let target = remote
                .branch(upstream.branch.as_str())
                .open()
                .perform(&tonk.operator)
                .await
                .map_err(|e| {
                    RepositoryError::Internal(format!(
                        "Failed to open remote branch '{}/{}': {}",
                        upstream.remote, upstream.branch, e
                    ))
                })?;
            // A configured upstream replaces the one configured before: a
            // branch tracks the one remote branch its configuration names.
            tonk_account::peer::repoint_upstream(&branch, &target, &tonk.operator)
                .await
                .map_err(|e| {
                    RepositoryError::Internal(format!(
                        "Failed to set upstream for branch '{}': {}",
                        branch_name, e
                    ))
                })?;
            log!(
                "Branch '{}' now tracks {}/{}",
                branch_name,
                upstream.remote,
                upstream.branch
            );
        }

        // Mirror the upstream on the meta branch (idempotent): the
        // local branch, the remote-side tracked branch, and the
        // tracking link between them.
        let tracked = concept.branch(upstream.branch.as_str());
        transaction = transaction
            .assert(replica.branch(branch_name.as_str()))
            .assert(tracked.clone())
            .assert(replica.branch(branch_name.as_str()).set_upstream(&tracked));
    }

    // `meta` is the repository's registry too, which recording the
    // upstreams above moved, so the commit builds on the head that left.
    meta.refresh(&tonk.operator).await.map_err(|e| {
        RepositoryError::Internal(format!("Failed to refresh meta for '{}': {}", name, e))
    })?;
    let changes = transaction.into_changes();
    let revision = meta
        .transact(|transaction| {
            std::future::ready(Ok::<_, dialog_repository::CommitError>(
                transaction.assert(changes.clone()),
            ))
        })
        .perform(&tonk.operator)
        .await
        .map_err(|e| {
            RepositoryError::Internal(format!(
                "Failed to commit meta for repository '{}': {}",
                name, e
            ))
        })?;

    // Drain the poll the meta commit scheduled.
    tonk.reactor.run_scheduled_polls(&tonk.operator).await;

    // Mirror the create path: tell listeners of the repository's
    // representation that its remotes/branches changed.
    broadcast(
        &format!("/api/repository/{name}"),
        &Notification {
            branch: META_BRANCH.to_string(),
            revision,
        },
    );

    // The upstream was just published on *this* loaded handle, but the
    // reactor caches a separate branch handle (opened earlier, e.g. when
    // the standard library was seeded) whose `upstream` cell predates it.
    // Sync reads through that cached handle, so without reconciling it the
    // pull would fail with `BranchHasNoUpstream` even though the upstream
    // is durable. Refresh each branch we wired so the cached handle
    // reflects it.
    for (branch_name, settings) in &configuration.branch {
        if settings.upstream.is_some() {
            tonk.reactor
                .refresh_branch(name, branch_name, &tonk.operator)
                .await
                .map_err(|e| {
                    RepositoryError::Internal(format!(
                        "Failed to refresh cached branch '{}' after wiring upstream: {}",
                        branch_name, e
                    ))
                })?;
        }
    }
    // Deliver the fresh snapshots the refresh scheduled for the rebound
    // subscriptions: without this drain a live view over a just-wired
    // branch waits for a commit that a quiet space never makes.
    tonk.reactor.run_scheduled_polls(&tonk.operator).await;

    Ok(effective)
}

/// Attach remotes (and branch upstreams) to an **existing**
/// repository — the opt-in counterpart to wiring a remote at create
/// time.
///
/// `POST /api/repository/{repo}/remote`. The body is a
/// [`RepositoryConfiguration`] — the same shape `PUT` accepts — so a
/// caller advertises the remote and the branch that tracks it exactly
/// as it would at creation:
///
/// ```json
/// { "remote": { "origin": { "address": … } },
///   "branch": { "main": { "upstream": { "remote": "origin", "branch": "main" } } } }
/// ```
///
/// Idempotent: a remote that already exists keeps its address and
/// subject (it is not recreated), and a branch already tracking the
/// requested upstream is left untouched (so its sync divergence base
/// isn't reset). Calling twice is a safe no-op.
///
/// Why this is opt-in rather than baked into `create_space`: the
/// access-service remote is useful for exercising the sync/invite
/// loop now, but production provisions sync differently. Keeping the
/// attach an explicit, isolated action means prod swaps this one call
/// instead of unpicking it from the create path, and a freshly
/// created repo stays local until something explicitly gives it a
/// remote.
#[wasm_compat]
pub async fn attach_remote(
    State(state): State<AppState>,
    Path(name): Path<String>,
    body_bytes: Bytes,
) -> Result<Json<RepositoryInfo>, TonkWorkerError> {
    log!("POST /api/repository/{}/remote", name);

    let configuration: RepositoryConfiguration = if body_bytes.is_empty() {
        RepositoryConfiguration::default()
    } else {
        serde_json::from_slice(&body_bytes)
            .map_err(|e| TonkWorkerError::Router(format!("Invalid request body: {e}")))?
    };

    // A read guard: provisioning is a round trip to the access service,
    // and the remote configuration commits serialize on their branch.
    let tonk = state.read().await.clone();

    let repository = tonk
        .profile
        .space(&name)
        .load()
        .perform(&tonk.operator)
        .await
        .map_err(|e| {
            TonkWorkerError::NotFound(format!("Repository '{}' not found: {}", name, e))
        })?;

    // Provision before attaching, for the same reason
    // [`enable_sync_inner`] does: a space created without an active
    // customer has no consumer row, and an upstream without one syncs to
    // a refused presign. Best effort here rather than fatal — this route
    // is also how a space is pointed at a remote that is not the
    // account's access service (a self-hosted endpoint, a test server),
    // where `/provider/add` against our own service is beside the point.
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    if !configuration.remote.is_empty() {
        match space_root_prefix(&tonk, &repository.did()).await {
            Ok(prefix) => {
                if let Err(error) =
                    super::customer::provision_consumer(&tonk, &repository.did(), &prefix, None)
                        .await
                {
                    log!("attach remote '{name}': provisioning skipped: {error}");
                }
            }
            Err(error) => {
                log!("attach remote '{name}': no root delegation to consent with: {error}")
            }
        }
    }

    ensure_remote_config(&tonk, &repository, &name, &configuration).await?;

    let info = build_repository_info(&tonk, &name, &repository).await;
    Ok(Json(info))
}

/// The pure remote-shape builder shared by the create and attach paths.
/// Native — no browser/service-worker scope needed.
#[cfg(all(test, not(all(target_arch = "wasm32", target_os = "unknown"))))]
mod space_config_tests {
    use super::space_config;

    #[test]
    fn it_builds_a_local_only_config_for_an_empty_remote() {
        let config = space_config("").unwrap();
        assert!(
            config.remote.is_empty(),
            "an empty remote must leave the space local-only"
        );
        let main = config.branch.get("main").expect("main branch present");
        assert!(
            main.upstream.is_none(),
            "a local-only space's main branch must have no upstream"
        );
    }

    #[test]
    fn it_treats_a_whitespace_remote_as_local_only() {
        let config = space_config("   ").unwrap();
        assert!(config.remote.is_empty());
        assert!(config.branch.get("main").unwrap().upstream.is_none());
    }

    #[test]
    fn it_wires_origin_and_tracks_main_for_a_remote_url() {
        let config = space_config("https://example.test/ucan/").unwrap();
        assert!(
            config.remote.contains_key("origin"),
            "a remote URL must register the origin remote"
        );
        let upstream = config
            .branch
            .get("main")
            .and_then(|b| b.upstream.as_ref())
            .expect("main must track an upstream when a remote is given");
        assert_eq!(upstream.remote, "origin");
        assert_eq!(upstream.branch, "main");
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod space_creation_feedback_tests {
    /// `command` sent as `this`.
    fn sent(command: &str, record: serde_json::Value, this: &str) -> serde_json::Value {
        serde_json::json!({ "invoke": { "command": command, "record": record, "this": this } })
    }

    use axum::{body::Body, http::Request};
    use tower::ServiceExt;

    async fn post(app: &axum::Router, path: &str, body: serde_json::Value) -> serde_json::Value {
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(path)
                    .header("content-type", "application/json")
                    .body(Body::from(body.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = response.status();
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        assert!(
            status.is_success(),
            "{status}: {}",
            String::from_utf8_lossy(&body)
        );
        serde_json::from_slice(&body).unwrap()
    }

    #[dialog_common::test]
    async fn profile_rename_reports_completion_for_each_request_including_unchanged_names() {
        let (app, state, _lsp) = crate::router::api_router_with_state(with_profile_library().await);
        let branch = state.read().await.active_branch.clone();
        for receipt in ["urn:uuid:rename-first", "urn:uuid:rename-unchanged"] {
            post(
                &app,
                &format!("/api/repository/profile:tonk/branch/{branch}/transact"),
                sent(
                    ":profile/rename",
                    serde_json::json!({ "name": "Ada" }),
                    receipt,
                ),
            )
            .await;
            let rows = post(&app, &format!("/api/repository/profile:tonk/branch/{branch}/query"), serde_json::json!({
                "predicate": { "with": {
                    "status": { "the": "xyz.tonk.profile-rename/status", "as": "Text", "cardinality": "one" },
                    "detail": { "the": "xyz.tonk.profile-rename/detail", "as": "Text", "cardinality": "one" }
                } },
                "terms": { "this": receipt, "status": { "?": { "name": "status" } }, "detail": { "?": { "name": "detail" } } }
            })).await;
            assert_eq!(rows[0]["this"], receipt);
            assert_eq!(rows[0]["fields"]["status"], "renamed", "{rows}");
        }
    }

    /// A profile rename, `followed` as the palette's is.
    fn rename(run: &str, name: &str, followed: bool) -> serde_json::Value {
        let mut sent = sent(":profile/rename", serde_json::json!({ "name": name }), run);
        if followed {
            sent["invoke"]["followed_at"] = serde_json::json!(1_700_000_000_000.0);
        }
        sent
    }

    /// The invocation of `run`, read the way the palette's `follow` reads
    /// it: one query, everything past `invoked` and `of` optional.
    fn invocation(run: &str) -> serde_json::Value {
        let field = |name: &str, kind: &str, optional: bool| {
            let mut field = serde_json::json!({
                "the": format!("xyz.tonk.invocation/{name}"), "as": kind, "cardinality": "one",
                "in": "session:"
            });
            if optional {
                field["optional"] = true.into();
            }
            field
        };
        serde_json::json!({
            "predicate": { "with": {
                "invoked": field("invoked", "Float", false),
                "of": field("of", "Entity", false),
                "answered": field("answered", "Entity", true),
                "failed": field("failed", "Text", true),
                "unhandled": field("unhandled", "Boolean", true),
                "output": field("output", "Entity", true)
            } },
            "terms": {
                "this": run,
                "invoked": { "?": { "name": "invoked" } },
                "of": { "?": { "name": "of" } },
                "answered": { "?": { "name": "answered" } },
                "failed": { "?": { "name": "failed" } },
                "unhandled": { "?": { "name": "unhandled" } },
                "output": { "?": { "name": "output" } }
            }
        })
    }

    /// Reads the invocation of `run` until `settled` says it got somewhere,
    /// since its answer lands a tick after the command does.
    async fn settled(
        app: &axum::Router,
        path: &str,
        run: &str,
        settled: impl Fn(&serde_json::Value) -> bool,
    ) -> serde_json::Value {
        let mut rows = serde_json::Value::Null;
        for _ in 0..200 {
            rows = post(app, path, invocation(run)).await;
            if rows.get(0).is_some_and(|row| settled(&row["fields"])) {
                return rows;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        panic!("the invocation of {run} never settled: {rows}");
    }

    /// A profile with its library installed, so the rules that follow an
    /// invocation are on its branch.
    async fn with_profile_library() -> super::TonkState {
        let tonk = super::profile_library_tests::test_state().await;
        super::reconcile_profile_library(&tonk)
            .await
            .expect("the profile library installs");
        tonk
    }

    /// A command run the way the palette runs it keeps its invocation in
    /// the stack's `session:` layer, through the same `/transact` and
    /// `/query` the page uses: answered for a provider that succeeded, and
    /// failed, saying why, for one that refused.
    #[dialog_common::test]
    async fn a_followed_command_keeps_how_it_went() {
        let (app, state, _lsp) = crate::router::api_router_with_state(with_profile_library().await);
        let branch = state.read().await.active_branch.clone();
        let transact = format!("/api/repository/profile:tonk/branch/{branch}/transact");
        let query = format!("/api/repository/profile:tonk/branch/{branch}/query");

        post(
            &app,
            &transact,
            rename("urn:uuid:palette-rename", "Ada", true),
        )
        .await;
        let done = settled(&app, &query, "urn:uuid:palette-rename", |fields| {
            !fields["answered"].is_null() || !fields["failed"].is_null()
        })
        .await;
        let fields = &done[0]["fields"];
        let of = fields["of"].clone();
        assert!(
            of.as_str().is_some_and(|of| of.starts_with("concept:")),
            "{done}"
        );
        assert_eq!(fields["invoked"], 1_700_000_000_000.0, "{done}");
        assert!(
            fields["failed"].is_null(),
            "a rename that took did not fail: {done}"
        );
        assert!(
            fields["unhandled"].is_null(),
            "a provider claimed it: {done}"
        );

        post(
            &app,
            &transact,
            rename("urn:uuid:palette-blank", "   ", true),
        )
        .await;
        let failed = settled(&app, &query, "urn:uuid:palette-blank", |fields| {
            !fields["answered"].is_null() || !fields["failed"].is_null()
        })
        .await;
        let fields = &failed[0]["fields"];
        assert!(
            fields["failed"]
                .as_str()
                .is_some_and(|why| !why.trim().is_empty()),
            "a refused rename says why: {failed}"
        );
        assert!(
            fields["answered"].is_null(),
            "a failed rename is not answered: {failed}"
        );

        // A later command on the branch does not sweep the first away: the
        // palette commits on every keystroke.
        let kept = post(&app, &query, invocation("urn:uuid:palette-rename")).await;
        assert_eq!(kept[0]["fields"]["of"], of, "{kept}");
    }

    /// A provider that reports progress and produces something leaves both
    /// on the invocation: creating a space says what it is doing as it
    /// goes, in words kept on its state, and produces the space.
    #[dialog_common::test]
    async fn a_followed_command_keeps_its_progress_and_its_output() {
        let (app, state, _lsp) = crate::router::api_router_with_state(with_profile_library().await);
        let branch = state.read().await.active_branch.clone();
        let transact = format!("/api/repository/profile:tonk/branch/{branch}/transact");
        let query = format!("/api/repository/profile:tonk/branch/{branch}/query");
        let run = "urn:uuid:palette-create";
        let mut claim = sent(
            ":space/create",
            serde_json::json!({ "name": "Followed" }),
            run,
        );
        claim["invoke"]["followed_at"] = serde_json::json!(1_700_000_000_000.0);
        post(&app, &transact, claim).await;
        let done = settled(&app, &query, run, |fields| {
            !fields["answered"].is_null() || !fields["failed"].is_null()
        })
        .await;
        let fields = &done[0]["fields"];
        assert!(fields["failed"].is_null(), "the space was created: {done}");
        let output = fields["output"].as_str().expect("it produced the space");
        let created = post(&app, &query, serde_json::json!({
            "predicate": { "with": {
                "detail": { "the": "xyz.tonk.space-creation/detail", "as": "Text", "cardinality": "one" }
            } },
            "terms": { "this": run, "detail": { "?": { "name": "detail" } } }
        }))
        .await;
        let href = created[0]["fields"]["detail"]
            .as_str()
            .expect("a destination");
        assert_eq!(
            Some(output),
            href.strip_prefix("/space/"),
            "the output is the space it made"
        );

        let states = post(&app, &query, serde_json::json!({
            "predicate": { "with": {
                "state": { "the": "xyz.tonk.invocation/state", "as": "Entity", "cardinality": "one", "in": "session:" }
            } },
            "terms": { "this": run, "state": { "?": { "name": "state" } } }
        }))
        .await;
        let reported = states[0]["fields"]["state"]
            .as_str()
            .expect("it reported progress");
        assert!(reported.starts_with("status:"), "{states}");
        let words = post(&app, &query, serde_json::json!({
            "predicate": { "with": {
                "status": { "the": "xyz.tonk.state/status", "as": "Text", "cardinality": "one", "in": "session:" }
            } },
            "terms": { "this": reported, "status": { "?": { "name": "status" } } }
        }))
        .await;
        assert!(
            words[0]["fields"]["status"]
                .as_str()
                .is_some_and(|said| !said.is_empty()),
            "the state it reported has words a person can be shown: {words}"
        );
    }

    /// A command nobody stamped (a keystroke's `intent/interpret`, a page's
    /// load) leaves no invocation, though its provider runs.
    #[dialog_common::test]
    async fn an_unstamped_command_leaves_no_invocation() {
        let (app, state, _lsp) = crate::router::api_router_with_state(with_profile_library().await);
        let branch = state.read().await.active_branch.clone();
        let transact = format!("/api/repository/profile:tonk/branch/{branch}/transact");
        let query = format!("/api/repository/profile:tonk/branch/{branch}/query");
        // Run a followed one after it, so once that one settled, the
        // unstamped one had every tick it would have needed.
        post(
            &app,
            &transact,
            rename("urn:uuid:quiet-rename", "Ada", false),
        )
        .await;
        post(
            &app,
            &transact,
            rename("urn:uuid:loud-rename", "Grace", true),
        )
        .await;
        settled(&app, &query, "urn:uuid:loud-rename", |fields| {
            !fields["answered"].is_null() || !fields["failed"].is_null()
        })
        .await;
        let rows = post(&app, &query, invocation("urn:uuid:quiet-rename")).await;
        assert_eq!(
            rows,
            serde_json::json!([]),
            "nothing follows an unstamped command"
        );
        let status = post(&app, &query, serde_json::json!({
            "predicate": { "with": {
                "status": { "the": "xyz.tonk.profile-rename/status", "as": "Text", "cardinality": "one" }
            } },
            "terms": { "this": "urn:uuid:quiet-rename", "status": { "?": { "name": "status" } } }
        }))
        .await;
        assert_eq!(
            status[0]["fields"]["status"], "renamed",
            "its provider still ran: {status}"
        );
    }

    #[dialog_common::test]
    async fn space_removal_reports_success_and_failure_for_the_submitted_request() {
        let (app, state, _lsp) = crate::router::api_router_with_state(with_profile_library().await);
        let branch = state.read().await.active_branch.clone();
        let record = serde_json::json!({ "name": "Removal test" });
        let claim = sent(":space/create", record, "urn:uuid:removal-create");
        post(
            &app,
            &format!("/api/repository/profile:tonk/branch/{branch}/transact"),
            claim,
        )
        .await;
        let created = post(&app, &format!("/api/repository/profile:tonk/branch/{branch}/query"), serde_json::json!({
            "predicate": { "with": { "detail": { "the": "xyz.tonk.space-creation/detail", "as": "Text", "cardinality": "one" } } },
            "terms": { "this": "urn:uuid:removal-create", "detail": { "?": { "name": "detail" } } }
        })).await;
        let subject = created[0]["fields"]["detail"]
            .as_str()
            .unwrap()
            .strip_prefix("/space/")
            .unwrap()
            .to_owned();
        {
            let tonk = state.read().await;
            let profile = tonk.profile.did();
            let replica = super::Replica::new(profile.clone(), profile);
            tonk.reactor
                .profile_repository()
                .branch(&tonk.active_branch)
                .transaction()
                .assert(replica.clone())
                .assert(replica.branch(super::PROFILE_BRANCH))
                .commit()
                .perform(&tonk.operator)
                .await
                .unwrap();
            tonk.reactor.run_scheduled_polls(&tonk.operator).await;
        }
        let profile = state.read().await.profile.did().to_string();
        for (receipt, subject, expected) in [
            ("urn:uuid:removal-success", subject, "removed"),
            ("urn:uuid:removal-failure", profile, "failed"),
        ] {
            post(
                &app,
                &format!("/api/repository/profile:tonk/branch/{branch}/transact"),
                sent(
                    ":space/remove",
                    serde_json::json!({ "subject": subject }),
                    receipt,
                ),
            )
            .await;
            let rows = post(&app, &format!("/api/repository/profile:tonk/branch/{branch}/query"), serde_json::json!({
                "predicate": { "with": {
                    "status": { "the": "xyz.tonk.space-removal/status", "as": "Text", "cardinality": "one" },
                    "detail": { "the": "xyz.tonk.space-removal/detail", "as": "Text", "cardinality": "one" }
                } },
                "terms": { "this": receipt, "status": { "?": { "name": "status" } }, "detail": { "?": { "name": "detail" } } }
            })).await;
            assert_eq!(rows[0]["this"], receipt);
            assert_eq!(rows[0]["fields"]["status"], expected, "{rows}");
        }
    }

    #[dialog_common::test]
    async fn space_creation_reports_a_seeded_destination_for_the_submitted_request() {
        let (app, state, _lsp) = crate::router::api_router_with_state(with_profile_library().await);
        let branch = state.read().await.active_branch.clone();
        let receipt = "urn:uuid:creation-test";
        let claim = sent(
            ":space/create",
            serde_json::json!({ "name": "Untitled" }),
            receipt,
        );
        post(
            &app,
            &format!("/api/repository/profile:tonk/branch/{branch}/transact"),
            claim,
        )
        .await;
        let query = serde_json::json!({
            "predicate": { "with": {
                "status": { "the": "xyz.tonk.space-creation/status", "as": "Text", "cardinality": "one" },
                "detail": { "the": "xyz.tonk.space-creation/detail", "as": "Text", "cardinality": "one" }
            } },
            "terms": { "this": receipt, "status": { "?": { "name": "status" } }, "detail": { "?": { "name": "detail" } } }
        });
        let rows = post(
            &app,
            &format!("/api/repository/profile:tonk/branch/{branch}/query"),
            query,
        )
        .await;
        assert_eq!(rows[0]["this"], receipt);
        assert_eq!(rows[0]["fields"]["status"], "created", "{rows}");
        let href = rows[0]["fields"]["detail"].as_str().unwrap();
        let key = href.strip_prefix("/space/").unwrap();
        // Read the committed library via the real query endpoint: a creation
        // result must never point at a destination that still needs seeding.
        let routes = post(
            &app,
            &format!("/api/repository/{key}/branch/main/query"),
            serde_json::json!({
                "predicate": { "with": { "path": { "the": "router.dialog/path", "cardinality": "many" } } },
                "terms": { "this": { "?": { "name": "this" } }, "path": { "?": { "name": "path" } } }
            }),
        )
        .await;
        let mut pages = routes.as_array().unwrap().iter();
        assert!(
            pages.any(|page| page["this"] == "workspace/shell:"),
            "the space's home page must be seeded before completion: {routes}"
        );
        // What a page reads of a variable with a type, `[(text ?model)]`.
        let typed = serde_json::json!([["/text", "/?model"]]);
        let mut pages = routes.as_array().unwrap().iter();
        assert!(
            pages.any(|page| page["fields"]["path"] == typed),
            "{routes}"
        );
    }
}

/// The pure untitled-label picker the create handler uses. Native.
#[cfg(all(test, not(all(target_arch = "wasm32", target_os = "unknown"))))]
mod asked_for_tests {
    use super::{given, stays};

    #[dialog_common::test]
    fn a_blank_text_is_none() {
        assert_eq!(
            given(Some(" https://a.test ".into())).as_deref(),
            Some("https://a.test")
        );
        assert_eq!(given(Some("  ".into())), None);
        assert_eq!(given(None), None);
    }

    #[dialog_common::test]
    fn a_new_space_is_opened_unless_the_create_says_not_to() {
        for said in [None, Some("true"), Some(""), Some("1")] {
            assert!(!stays(said), "{said:?}");
        }
        assert!(stays(Some("false")) && stays(Some(" 0 ")));
    }
}

#[cfg(test)]
mod next_untitled_label_tests {
    use super::next_untitled_label;

    fn labels(labels: &[&str]) -> Vec<String> {
        labels.iter().map(|label| label.to_string()).collect()
    }

    #[test]
    fn it_starts_at_bare_untitled() {
        assert_eq!(next_untitled_label(labels(&[])), "Untitled");
    }

    #[test]
    fn it_ignores_named_spaces() {
        assert_eq!(
            next_untitled_label(labels(&["pictures", "notes"])),
            "Untitled",
        );
    }

    #[test]
    fn it_numbers_from_two_after_the_bare_label() {
        assert_eq!(
            next_untitled_label(labels(&["Untitled", "pictures"])),
            "Untitled 2",
        );
    }

    #[test]
    fn it_fills_the_smallest_gap() {
        assert_eq!(
            next_untitled_label(labels(&["Untitled", "Untitled 3"])),
            "Untitled 2",
        );
        assert_eq!(
            next_untitled_label(labels(&["Untitled 2", "Untitled 3"])),
            "Untitled",
        );
    }

    #[test]
    fn it_counts_past_a_dense_run() {
        assert_eq!(
            next_untitled_label(labels(&["Untitled", "Untitled 2", "Untitled 3"])),
            "Untitled 4",
        );
    }

    #[test]
    fn it_ignores_near_misses() {
        // Prefixes without the ` <n>` shape, or with a non-ordinal
        // suffix, are user-typed names — not part of the sequence.
        assert_eq!(
            next_untitled_label(labels(&[
                "Untitled draft",
                "Untitled2",
                "Untitled 0",
                "untitled",
            ])),
            "Untitled",
        );
    }

    #[test]
    fn it_trims_surrounding_whitespace() {
        assert_eq!(next_untitled_label(labels(&["  Untitled  "])), "Untitled 2");
    }
}

#[cfg(all(test, not(all(target_arch = "wasm32", target_os = "unknown"))))]
mod rename_repository_tests {
    use super::*;
    use crate::router::command::{CommandOrigin, invoke_commands};
    use tonk_schema::RepositoryDescription;

    /// Every name-bearing record for `key`, read back the way its
    /// consumers read them: the space's own [`RepositoryName`] on its
    /// content branch (what the space renders), and the profile
    /// branch's [`tonk_schema::SpaceName`] directory mirror (what a
    /// device that never replicated the space labels it by).
    async fn names(state: &crate::router::AppState, key: &str) -> (Vec<String>, Vec<String>) {
        let tonk = state.read().await;
        let content = tonk
            .reactor
            .repository(key)
            .branch(CONTENT_BRANCH)
            .acquire(&tonk.operator)
            .await
            .expect("content branch opens");
        let space: Vec<RepositoryName> = content
            .handle()
            .query()
            .select(Query::<RepositoryName> {
                this: Term::var("this"),
                name: Term::var("name"),
            })
            .perform(&tonk.operator)
            .try_vec()
            .await
            .expect("repository-name query");
        let profile_branch = tonk
            .reactor
            .profile_repository()
            .branch(&tonk.active_branch)
            .acquire(&tonk.operator)
            .await
            .expect("profile branch opens");
        let mirror: Vec<tonk_schema::SpaceName> = profile_branch
            .handle()
            .query()
            .select(Query::<tonk_schema::SpaceName> {
                this: Term::var("this"),
                name: Term::var("name"),
            })
            .perform(&tonk.operator)
            .try_vec()
            .await
            .expect("space-name mirror query");
        (
            space.into_iter().map(|row| row.name.0).collect(),
            mirror.into_iter().map(|row| row.name.0).collect(),
        )
    }

    #[dialog_common::test]
    async fn it_persists_a_create_description_in_content_and_the_directory() {
        let state = crate::router::command::tests::native::test_state().await;
        let key = create_space_inner(
            &state,
            "Field Notes",
            Some("Observations shared across devices"),
        )
        .await
        .expect("the described space creates");
        let tonk = state.read().await;
        let content = tonk
            .reactor
            .repository(&key)
            .branch(CONTENT_BRANCH)
            .acquire(&tonk.operator)
            .await
            .expect("content branch opens");
        let authored: Vec<RepositoryDescription> = content
            .handle()
            .query()
            .select(Query::<RepositoryDescription> {
                this: Term::var("this"),
                description: Term::var("description"),
            })
            .perform(&tonk.operator)
            .try_vec()
            .await
            .expect("repository-description query");
        let profile = tonk
            .reactor
            .profile_repository()
            .branch(&tonk.active_branch)
            .acquire(&tonk.operator)
            .await
            .expect("profile branch opens");
        let mirrored: Vec<SpaceDescription> = profile
            .handle()
            .query()
            .select(Query::<SpaceDescription> {
                this: Term::var("this"),
                description: Term::var("description"),
            })
            .perform(&tonk.operator)
            .try_vec()
            .await
            .expect("space-description mirror query");
        assert_eq!(
            authored
                .into_iter()
                .map(|row| row.description.0)
                .collect::<Vec<_>>(),
            ["Observations shared across devices"]
        );
        assert_eq!(
            mirrored
                .into_iter()
                .map(|row| row.description.0)
                .collect::<Vec<_>>(),
            ["Observations shared across devices"]
        );
    }

    /// A space renaming ITSELF — the one space-side command with a
    /// write outside its own branch. Dispatched with the space as
    /// origin (the vocabulary split keeps `RenameRepository` in the
    /// space registry for exactly this), the provider must land the
    /// name in BOTH records: the space's own `RepositoryName` and the
    /// profile's `SpaceName` directory mirror. A regression that
    /// updates only one desynchronizes what the space shows from what
    /// the Hub of a non-replicated device shows.
    #[dialog_common::test]
    async fn it_updates_both_records_when_a_space_renames_itself() {
        let state = crate::router::command::tests::native::test_state().await;
        let key = create_space_inner(&state, "Before Rename", None)
            .await
            .expect("the space creates");

        let record = serde_json::json!({ "space": key, "name": "After Rename" });
        let changes = crate::router::command::tests::sends(":tonk/rename-repository", record);
        invoke_commands(
            &state,
            CommandOrigin {
                repo: key.clone(),
                branch: CONTENT_BRANCH.to_string(),
                client: None,
            },
            changes,
        )
        .await;

        let (space, mirror) = names(&state, &key).await;
        assert_eq!(
            space,
            vec!["After Rename".to_string()],
            "the space's own RepositoryName record carries the new name"
        );
        assert_eq!(
            mirror,
            vec!["After Rename".to_string()],
            "the profile's SpaceName directory mirror carries the new name"
        );
    }

    fn rename(space: &str, name: &str) -> tonk_schema::command::RenameRepository {
        tonk_schema::command::RenameRepository {
            this: "cmd:rename".parse().unwrap(),
            name: name.into(),
            space: space.parse().unwrap(),
        }
    }

    /// A space renaming itself through the provider reports the renamed
    /// space as its outcome.
    #[dialog_common::test]
    async fn it_reports_the_renamed_space_as_the_outcome() {
        let state = crate::router::command::tests::native::test_state().await;
        let key = create_space_inner(&state, "Before", None).await.unwrap();
        let env = crate::router::CommandEnv::new(
            state.clone(),
            CommandOrigin {
                repo: key.clone(),
                branch: CONTENT_BRANCH.into(),
                client: None,
            },
        );
        let outcome =
            dialog_capability::Provider::<tonk_schema::command::RenameRepository>::execute(
                &env,
                rename(&key, "After"),
            )
            .await;
        assert_eq!(
            outcome,
            Done::with(key.parse::<dialog_corpus::Entity>().unwrap())
        );
    }

    /// A space's branch cannot rename a different space: the outcome is
    /// the containment refusal, and the target keeps its name in both
    /// records.
    #[dialog_common::test]
    async fn it_refuses_to_rename_another_space_and_writes_nothing() {
        let state = crate::router::command::tests::native::test_state().await;
        let asking = create_space_inner(&state, "Asking", None).await.unwrap();
        let target = create_space_inner(&state, "Target", None).await.unwrap();
        let before = names(&state, &target).await;
        let env = crate::router::CommandEnv::new(
            state.clone(),
            CommandOrigin {
                repo: asking,
                branch: CONTENT_BRANCH.into(),
                client: None,
            },
        );
        let outcome =
            dialog_capability::Provider::<tonk_schema::command::RenameRepository>::execute(
                &env,
                rename(&target, "Hijacked"),
            )
            .await;
        assert!(
            matches!(&outcome, Err(failure) if failure.0.contains("only rename itself")),
            "{outcome:?}"
        );
        assert_eq!(names(&state, &target).await, before);
    }

    /// Removing a space is the profile's to do: a space's branch asking
    /// to remove another is refused, and the target is still there.
    #[dialog_common::test]
    async fn it_refuses_to_remove_a_space_from_a_space_branch() {
        let state = crate::router::command::tests::native::test_state().await;
        let asking = create_space_inner(&state, "Asking", None).await.unwrap();
        let target = create_space_inner(&state, "Kept", None).await.unwrap();
        let env = crate::router::CommandEnv::new(
            state.clone(),
            CommandOrigin {
                repo: asking,
                branch: CONTENT_BRANCH.into(),
                client: None,
            },
        );
        let outcome = dialog_capability::Provider::<tonk_schema::command::RemoveSpace>::execute(
            &env,
            tonk_schema::command::RemoveSpace {
                this: "cmd:remove".parse().unwrap(),
                subject: target.parse().unwrap(),
            },
        )
        .await;
        assert!(
            matches!(&outcome, Err(failure) if failure.0.contains("only be removed from the profile")),
            "{outcome:?}"
        );
        let (space, mut mirror) = names(&state, &target).await;
        assert_eq!(space, ["Kept"]);
        // The profile mirrors every space's name, the asking one's too:
        // both are still listed, so nothing was removed.
        mirror.sort();
        assert_eq!(mirror, ["Asking", "Kept"]);
    }

    /// A check for updates naming something that is not a space's DID
    /// fails with an outcome saying so.
    #[dialog_common::test]
    async fn it_fails_an_update_check_for_something_that_is_not_a_space() {
        let state = crate::router::command::tests::native::test_state().await;
        let env = crate::router::CommandEnv::new(state, CommandOrigin::default());
        let outcome = dialog_capability::Provider::<tonk_schema::command::CheckUpdate>::execute(
            &env,
            tonk_schema::command::CheckUpdate {
                this: "cmd:check".parse().unwrap(),
                time: 0.0,
                space: "id:not-a-space".parse().unwrap(),
            },
        )
        .await;
        assert!(
            matches!(&outcome, Err(failure) if failure.0.contains("not a space's identity")),
            "{outcome:?}"
        );
    }

    /// A blank display name is refused rather than reported as saved.
    #[dialog_common::test]
    async fn it_refuses_a_blank_display_name() {
        let state = crate::router::command::tests::native::test_state().await;
        let env = crate::router::CommandEnv::new(state, CommandOrigin::default());
        let outcome = dialog_capability::Provider::<tonk_schema::command::ProfileRename>::execute(
            &env,
            tonk_schema::command::ProfileRename {
                this: "cmd:profile-rename".parse().unwrap(),
                name: "   ".into(),
            },
        )
        .await;
        assert!(
            matches!(&outcome, Err(failure) if failure.0.contains("blank")),
            "{outcome:?}"
        );
    }
}

#[cfg(all(test, not(all(target_arch = "wasm32", target_os = "unknown"))))]
mod invite_chain_tests {
    use super::*;

    /// The `Authorization` rows a mint records on the content branch —
    /// the durable half of an invite, carrying the base58 proof chain.
    async fn authorizations(
        state: &crate::router::AppState,
        repo: &str,
    ) -> Vec<tonk_schema::command::Authorization> {
        let tonk = state.read().await;
        let branch = tonk
            .reactor
            .repository(repo)
            .branch(CONTENT_BRANCH)
            .acquire(&tonk.operator)
            .await
            .expect("content branch opens");
        branch
            .handle()
            .query()
            .select(Query::<tonk_schema::command::Authorization> {
                this: Term::var("this"),
                proof: Term::var("proof"),
                remote: Term::var("remote"),
            })
            .perform(&tonk.operator)
            .try_vec()
            .await
            .expect("authorization query")
    }

    /// The chain a real mint produces, via the real path end to end: a
    /// linked, activated account against a live access service,
    /// `create_space_inner` (which delegates the fresh space to the
    /// ACCOUNT), `enable_sync_inner` (which provisions and attaches the
    /// remote), then `run_invite`.
    ///
    /// The shape pinned is `space → account → profile → membership`, and
    /// its durability: an invite is claimed hours or days after minting,
    /// so the presign path's session-bounded operator claim must never
    /// appear in it — the two claims live one seam apart
    /// (`Delegate::perform` binds the profile signer; the presign's
    /// `Authorize` binds the operator's), and nothing else fails if a
    /// refactor swaps them. The links would just start dying within
    /// `SESSION_TTL_SECONDS` (12h) of minting.
    #[dialog_common::test]
    async fn it_mints_the_durable_space_account_profile_membership_chain() {
        let (tonk, service, root, remote) =
            crate::router::account_state::tests::ready_account_state(None).await;
        let profile_did = tonk.profile.did().to_string();
        let operator_did = tonk.operator.did().to_string();
        let session_expiry = tonk.session_expires_at;
        let account_did = root.did().to_string();

        // A creation custodies the space seed to the account's sealed
        // recipient, which a real ceremony hands back with the root; the
        // base fixture deliberately leaves it unpublished, so record one
        // the way `persist_test_root` does.
        let recipient =
            tonk_identity::envelope::AccountSecret::from_bytes(zeroize::Zeroizing::new([7u8; 32]))
                .secret()
                .did();
        let grant =
            tonk_identity::delegation::mint_device_delegation(root.clone(), &tonk.profile.did())
                .await
                .expect("the device grant mints");
        crate::router::identity::persist_root(
            &tonk,
            tonk_worker_api::SaveRootRequest {
                credential_id: "invite-chain-test".to_string(),
                delegation_hex: hex::encode(grant.to_bytes().expect("the grant serializes")),
                passkey: None,
                encryption_key: Some(recipient.to_string()),
            },
        )
        .await
        .expect("the root persists with a recipient");
        let state: crate::router::AppState = std::sync::Arc::new(crate::StateLock::new(tonk));

        let key = create_space_inner(&state, "Invite Chain", None)
            .await
            .expect("the space creates");
        enable_sync_inner(&state, &key, &remote)
            .await
            .expect("the remote attaches");

        let env =
            crate::router::CommandEnv::new(state.clone(), crate::router::CommandOrigin::default());
        run_invite(&env, &key, 1.0).await.expect("the mint settles");
        drop(env);

        let rows = authorizations(&state, &key).await;
        assert_eq!(rows.len(), 1, "the mint records one authorization");
        assert_eq!(
            rows[0].this.to_string(),
            key,
            "the Authorization row is keyed on the space subject (cardinality-one per space)"
        );
        let bytes = bs58::decode(&rows[0].proof.0)
            .into_vec()
            .expect("the proof is base58");
        let chain =
            DelegationChain::try_from(bytes.as_slice()).expect("the proof parses as a chain");
        // The membership principal is freshly minted per invite; the chain's
        // audience is the only place it appears.
        let membership = chain.audience().to_string();
        for held in [&key, &account_did, &profile_did, &operator_did] {
            assert_ne!(
                &membership, held,
                "the membership keypair is fresh, not a principal this device holds"
            );
        }
        let hops: Vec<_> = chain.proofs().collect();

        assert_eq!(
            hops.len(),
            3,
            "the chain is space → account → profile → membership"
        );
        assert_eq!(
            hops[0].issuer().to_string(),
            key,
            "the space signs its consent"
        );
        assert_eq!(
            hops[0].audience().to_string(),
            account_did,
            "creation delegates the space to the ACCOUNT, not the device"
        );
        assert_eq!(hops[1].issuer().to_string(), account_did);
        assert_eq!(
            hops[1].audience().to_string(),
            profile_did,
            "the link ceremony's account → profile grant bridges to this device"
        );
        assert_eq!(hops[2].issuer().to_string(), profile_did);
        assert_eq!(
            hops[2].audience().to_string(),
            membership,
            "the profile signs the membership leaf"
        );
        for hop in &hops {
            assert_ne!(
                hop.issuer().to_string(),
                operator_did,
                "no hop may be issued by the session-scoped operator"
            );
            if let Some(expiration) = hop.expiration() {
                assert!(
                    expiration.to_unix() > session_expiry,
                    "a hop expiring at {} dies with the operator session ({})",
                    expiration.to_unix(),
                    session_expiry,
                );
            }
        }

        // The minted link, read back through the overlay `Credential` the
        // share view renders, opens the space and redeems the chain above
        // through the ticket the space keeps for the membership key.
        {
            use tonk_schema::command::Credential;
            let tonk = state.read().await;
            let branch = tonk
                .reactor
                .repository(&key)
                .branch(CONTENT_BRANCH)
                .acquire(&tonk.operator)
                .await
                .expect("content branch opens");
            let credentials: Vec<Credential> = branch
                .state
                .stack()
                .query()
                .select(Query::<Credential> {
                    this: Term::var("this"),
                    seed: Term::var("seed"),
                    link: Term::var("link"),
                })
                .perform(&tonk.operator)
                .try_vec()
                .await
                .expect("credential query");
            assert_eq!(credentials.len(), 1, "the mint records one credential");
            // The link lives on the host actually serving the space —
            // the origin derived from its access endpoint — never on the
            // minting surface or the hardcoded production base.
            let link = credentials[0].link.0.clone();
            let serving = url::Url::parse(&remote).expect("the fixture remote is a URL");
            assert_eq!(
                url::Url::parse(&link).expect("the link is a URL").origin(),
                serving.origin(),
                "the minted link is rooted on the space's serving host"
            );
            // The fixture host provides conforming shortening (content
            // hash + redirect), so the mint MUST have delivered a short
            // link. Asserted rather than tolerated: the url the mint
            // delivers is the one the share control copies, and a mint
            // that quietly fell back to the long form is the regression
            // this pins.
            assert!(
                tonk_invite::shortcut::is_shortcut(&link),
                "the fixture shortens, so the minted link must be a shortcut, not {link}"
            );
            let resolved = if tonk_invite::shortcut::is_shortcut(&link) {
                let client = reqwest::Client::builder()
                    .redirect(reqwest::redirect::Policy::none())
                    .build()
                    .expect("probe client builds");
                let response = client
                    .get(&link)
                    .send()
                    .await
                    .expect("the short link answers");
                assert!(
                    response.status().is_redirection(),
                    "a short link redirects (got HTTP {})",
                    response.status()
                );
                let location = response
                    .headers()
                    .get(reqwest::header::LOCATION)
                    .and_then(|value| value.to_str().ok())
                    .expect("the redirect carries a Location");
                tonk_invite::shortcut::resolve_location(&link, location)
                    .expect("the redirect resolves")
            } else {
                link
            };
            // The link is the space's address with the membership key's
            // seed; the grant itself waits in the space as that key's
            // ticket, which the key claims from the serving host.
            let ticket = tonk_invite::Ticket::parse_url(&resolved)
                .unwrap_or_else(|e| panic!("link {resolved} did not parse: {e}"))
                .unwrap_or_else(|| panic!("link {resolved} is not a ticket link"));
            assert_eq!(
                ticket.subject().to_string(),
                key,
                "the link opens the space it invites into"
            );
            let holder = ticket.holder().await.expect("the seed survives shortening");
            assert_eq!(
                holder.did().to_string(),
                membership,
                "the link's seed derives the membership key"
            );
            let holder_did = holder.did();
            let claimed = tonk_account::ticket::claim(
                ticket.remote(),
                holder,
                &holder_did,
                None,
                ticket.subject(),
            )
            .await
            .expect("the serving host answers the claim")
            .expect("the space keeps the membership key's ticket");
            assert_eq!(claimed, bytes, "the ticket is the chain the mint recorded");
            let minted = ticket
                .redeem(&claimed)
                .await
                .expect("the ticket redeems as an invite");
            assert_eq!(
                minted.space_name.as_deref(),
                Some("Invite Chain"),
                "the ticket names the space it invites into"
            );
            assert!(
                matches!(minted.audience, tonk_invite::InviteAudience::Open { .. }),
                "a ticket redeems as an audience-open invite"
            );
        }

        // Fixture cleanup, the way account_state's own tests do it.
        let account_key = {
            let tonk = state.read().await;
            crate::router::account_state::require_ready_account_state(&tonk)
                .await
                .expect("the linked account is ready")
                .key
                .clone()
        };
        let tonk = std::sync::Arc::try_unwrap(state)
            .unwrap_or_else(|_| panic!("the state has no other holders"))
            .into_inner();
        crate::router::account_state::tests::discard(tonk, &account_key);
        drop(service);
    }
}

#[cfg(all(test, not(all(target_arch = "wasm32", target_os = "unknown"))))]
mod invite_fallback_tests {
    /// A shortcut host that does not answer leaves the full URL standing.
    ///
    /// Shortening is a convenience, so every way it can fail has to end
    /// with a link the recipient can still open: a 400 for a target over
    /// the service's size cap, a 404 or 405 from a host serving no
    /// shortcut route, a 200 from a blob store that stored the bytes
    /// without understanding them, a probe that never redirects. Port 1
    /// on loopback refuses immediately, which is the same `Err` arm all
    /// of those land in.
    ///
    /// What this pins is the recovery, the part with no other coverage:
    /// the fallback yields the url UNCHANGED — not an error that would
    /// fail the mint, not an empty string, and with the seed fragment
    /// still attached, since a link that lost its `#seed` would look
    /// fine and redeem into nothing.
    #[dialog_common::test]
    async fn it_falls_back_to_the_full_url_when_the_shortcut_fails() {
        let full = "http://127.0.0.1:1/join?access=PROOF&tonk_channel=reshare#SEED";
        assert_eq!(
            super::shortened_or_full(full.to_owned()).await,
            full,
            "a refused shortcut must yield the full URL, verbatim"
        );

        // A url no shortcut request can even be derived from must fall
        // back rather than propagate.
        let unshortenable = "not a url";
        assert_eq!(
            super::shortened_or_full(unshortenable.to_owned()).await,
            unshortenable,
            "a url the shortcut request cannot be derived from must yield itself"
        );
    }
}

#[cfg(all(test, not(all(target_arch = "wasm32", target_os = "unknown"))))]
mod rename_outcome_tests {
    use super::{RenameOutcome, rename_outcome};
    use crate::RepositoryError;

    #[dialog_common::test]
    fn it_maps_a_failed_rename_to_failed_rather_than_success() {
        // `PauseSyncHandler` logs and returns on a missing replica. Rename must
        // not: a silently-dropped rename looks successful to the user, which is
        // the exact failure class this design attacks.
        // `RepositoryError` has no `NotFound` variant — an absent replica
        // surfaces as `Internal` from the acquire.
        let outcome = rename_outcome(Err(RepositoryError::Internal("no such replica".into())));
        assert_eq!(outcome, RenameOutcome::Failed);
    }

    #[dialog_common::test]
    fn it_maps_a_successful_rename_to_renamed() {
        assert_eq!(rename_outcome(Ok(())), RenameOutcome::Renamed);
    }

    #[dialog_common::test]
    fn it_asks_for_verification_when_a_display_name_rename_precedes_activation() {
        let detail = super::profile_rename_failure_detail(
            &crate::TonkWorkerError::AccountStateUnavailable("not ready".into()),
        );
        assert!(detail.contains("verify your email"), "{detail}");
        assert!(
            !detail.contains("not ready"),
            "the diagnostic must not leak: {detail}"
        );
    }

    #[dialog_common::test]
    fn it_keeps_the_generic_retry_hint_for_other_display_name_failures() {
        let detail = super::profile_rename_failure_detail(&crate::TonkWorkerError::Internal(
            "failed to persist profile name override: boom".into(),
        ));
        assert_eq!(detail, "Couldn't save your display name. Try again.");
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
pub(super) mod library_tests;

#[cfg(test)]
pub(crate) mod profile_library_tests {
    use super::*;
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    use wasm_bindgen_test::wasm_bindgen_test_configure;
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    wasm_bindgen_test_configure!(run_in_service_worker);

    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    pub(crate) async fn test_state() -> TonkState {
        use std::sync::atomic::{AtomicU64, Ordering};

        static NEXT: AtomicU64 = AtomicU64::new(0);
        let name = format!(
            "profile-library-native-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        );
        // Isolate the directory-level system key as well as the profile.
        let directory = dialog_effects::storage::Directory::At(
            std::env::temp_dir()
                .join(&name)
                .to_string_lossy()
                .into_owned(),
        );
        let (storage, profile) = crate::device::open_profile_at(&name, directory.clone())
            .await
            .expect("test profile opens");
        let session = crate::session::open(&profile)
            .await
            .expect("test session opens");
        TonkState::from_parts(
            session.operator,
            session.expires_at,
            crate::router::repository::PROFILE_BRANCH.to_owned(),
            crate::worker::TonkShared {
                seed_upgrades: Default::default(),
                profile: profile.clone(),
                storage,
                profile_name: name.clone(),
                reactor: crate::reactor_for(profile.credential().clone()),
                admission: Default::default(),
                reject_admission_content_reads: Default::default(),
                retiring: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
                view_bindings: Default::default(),
                bridges: Default::default(),
                sync_queue: Default::default(),
                commands: crate::router::command_providers(),
                clients: Default::default(),
                account_keys: Default::default(),
                profile_library: Default::default(),
                registry: crate::device::Registry::new(name, directory),
                profile_transition: Default::default(),
                context_generation: Default::default(),
                profile_swaps: Default::default(),
                profile_hydration: Default::default(),
            },
        )
    }

    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    async fn test_state() -> TonkState {
        crate::router::tests::test_state_without_root().await
    }
}

/// Those that need a service worker.
#[cfg(all(test, target_arch = "wasm32", target_os = "unknown"))]
mod tests {
    use wasm_bindgen_test::wasm_bindgen_test_configure;
    wasm_bindgen_test_configure!(run_in_service_worker);

    /// A refusal the user is in the middle of fixing keeps the request
    /// open.
    ///
    /// `needs-account` and `not-synced` both end in a link once the
    /// thing they name arrives, so reporting them as terminal would stop
    /// the control on `failed` while the share is still going.
    #[dialog_common::test]
    fn it_keeps_a_repairable_refusal_open() {
        use super::invite_status_for;
        use tonk_schema::command::InviteState;
        use tonk_worker_api::share;

        assert_eq!(
            invite_status_for(share::BLOCKED_NEEDS_ACCOUNT),
            InviteState::REQUESTED,
            "the worker is off getting an account; the share has not failed",
        );
        assert_eq!(
            invite_status_for(share::BLOCKED_NOT_SYNCED),
            InviteState::REQUESTED,
            "attaching a remote still ends in a link",
        );
        // Terminal: nothing the user or the worker does next helps.
        assert_eq!(
            invite_status_for(share::BLOCKED_SUSPENDED),
            InviteState::SUSPENDED,
        );
        assert_eq!(
            invite_status_for(share::BLOCKED_UNSHAREABLE_REMOTE),
            InviteState::UNSHAREABLE,
        );
    }

    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use tower::ServiceExt;

    use axum::Router;
    use dialog_remote_ucan::UcanAddress;
    use dialog_repository::SiteAddress;

    use super::{
        BranchConfiguration, RemoteConfiguration, RepositoryConfiguration, RepositoryInfo,
        existing_space_labels,
    };
    use crate::router::command::tests::sends;
    use crate::router::tests::{content_invitations, put_repo, put_repo_info};
    use crate::router::{AppState, CreateInviteResponse, api_router_with_state, tests::test_state};

    /// A created space's key is held for the account: the repository stores
    /// the verifier, the space still proves for the operator through
    /// `space -> account -> device`, and the key is held sealed to the
    /// account, with a copy the device keeps.
    #[dialog_common::test]
    async fn it_creates_a_space_with_a_public_key_and_custodies_its_seed() {
        use dialog_capability::Subject;
        use dialog_effects::Use;
        use dialog_repository::RepositoryExt as _;
        use dialog_varsig::Principal as _;

        let (app, state, _lsp) = api_router_with_state(test_state().await);
        let key = put_repo(&app, "public-key-space").await;
        let tonk = state.read().await;
        let repository: dialog_repository::Repository = tonk
            .profile
            .space(&key)
            .load()
            .perform(&tonk.operator)
            .await
            .unwrap();
        assert!(
            repository.try_access().is_none(),
            "the repository stores only the verifier",
        );
        let subject = repository.did();

        tonk.profile
            .access()
            .prove(Subject::from(subject.clone()).attenuate(Use))
            .audience(&tonk.operator)
            .perform(&tonk.operator)
            .await
            .expect("the space proves through the account without its own key");

        let held = dialog_repository::secrets::held_principal(
            tonk.profile.state(),
            &subject,
            &tonk.profile,
        )
        .await
        .unwrap()
        .expect("the space's key is held");
        assert_eq!(held.kind, tonk_schema::SeedKind::Space.held());
        assert_eq!(
            held.to,
            tonk.profile.authority().await.unwrap(),
            "held for the account"
        );
        assert!(
            tonk.profile.holds_key(&subject).await.unwrap(),
            "the device keeps its copy"
        );
    }

    /// Create a fresh repo and return its router, wrapped state, and
    /// minted routing key. PUTs a branchless `{}` so the worker seeds
    /// nothing — the test drives seeding / attaching itself. The `main`
    /// branch is created on first write. `label` is only a display
    /// name; every create mints a fresh identity, so runs never collide.
    async fn fresh_repo(label: &str) -> (Router, AppState, String) {
        let (app, state, _lsp) = api_router_with_state(test_state().await);
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(format!("/api/repository/{label}"))
                    .method("PUT")
                    .header("content-type", "application/json")
                    .body(Body::from("{}"))
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = response.status();
        assert_eq!(
            status,
            StatusCode::CREATED,
            "expected 201 from PUT /api/repository/{label}, got {status}",
        );
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let info: RepositoryInfo = serde_json::from_slice(&body).unwrap();
        (app, state, info.name)
    }

    /// A profile holding one space, signed out of its account.
    ///
    /// The local profile-name override belongs to this state: with an account
    /// attached, a rename adopts the account's display name instead. Signing
    /// out is how a device reaches it while still holding spaces — creating
    /// them without an account is what the account gate refuses.
    #[dialog_common::test]
    async fn rename_mirrors_the_name_into_the_account_directory() {
        use dialog_query::{Output as _, Query, Term};

        let (app, state, key) = fresh_repo("rename-directory-mirror").await;
        attach(
            &app,
            &key,
            &origin_config("https://sync.example.test/ucan/"),
        )
        .await;

        let env = crate::router::CommandEnv::new(state.clone(), Default::default());
        super::run_rename_repository(&env, &key, "renamed-garden")
            .await
            .unwrap();

        let tonk = state.read().await;
        let subject: dialog_varsig::Did = key.parse().unwrap();
        let main = tonk
            .reactor
            .profile_repository()
            .branch(&tonk.active_branch)
            .acquire(&tonk.operator)
            .await
            .unwrap();
        let names: Vec<tonk_schema::SpaceName> = main
            .handle()
            .query()
            .select(Query::<tonk_schema::SpaceName> {
                this: Term::from(tonk_schema::prelude::DidExt::this(&subject)),
                name: Term::var("name"),
            })
            .perform(&tonk.operator)
            .try_vec()
            .await
            .unwrap();
        assert_eq!(
            names.first().map(|row| row.name.0.as_str()),
            Some("renamed-garden"),
            "the rename lands in the account directory so unreplicated \
             devices can label the space"
        );
    }

    #[dialog_common::test]
    async fn enable_sync_records_the_preserved_upstream_in_the_directory() {
        use dialog_query::{Output as _, Query, Term};
        use tonk_schema::domain::remote::Origin as RemoteOrigin;

        let (app, state, key) = fresh_repo("preserved-directory-upstream").await;
        attach(
            &app,
            &key,
            &origin_config("https://actual-sync.example.test/ucan/"),
        )
        .await;

        super::enable_sync_inner(&state, &key, "https://form-repair.example.test/ucan/")
            .await
            .unwrap();

        let tonk = state.read().await;
        let subject: dialog_varsig::Did = key.parse().unwrap();
        let main = tonk
            .reactor
            .profile_repository()
            .branch(&tonk.active_branch)
            .acquire(&tonk.operator)
            .await
            .unwrap();
        let remotes: Vec<super::Remote> = main
            .handle()
            .query()
            .select(Query::<super::Remote> {
                this: Term::var("this"),
                name: Term::var("name"),
                origin: Term::from(RemoteOrigin::from(tonk_schema::prelude::DidExt::this(
                    &subject,
                ))),
                subject: Term::var("subject"),
                address: Term::var("address"),
            })
            .perform(&tonk.operator)
            .try_vec()
            .await
            .unwrap();
        let addresses: Vec<String> = remotes
            .iter()
            .filter_map(|row| {
                tonk_schema::domain::remote::Address::decode(&row.address)
                    .ok()
                    .map(|address| format!("{address:?}"))
            })
            .collect();
        assert!(
            addresses
                .iter()
                .any(|address| address.contains("actual-sync.example.test")),
            "the directory records the PRESERVED configured upstream, not \
             the form-supplied repair URL: {addresses:?}"
        );
    }

    async fn fresh_repo_signed_out(label: &str) -> (Router, AppState, String) {
        let (app, state, key) = fresh_repo(label).await;
        {
            let tonk = state.read().await;
            crate::router::account::detach_test_account(&tonk)
                .await
                .expect("the test account detaches");
        }
        (app, state, key)
    }

    /// A freshly created repo reports exactly its founder as a member,
    /// named, marked `is_self`, with no inviter.
    #[dialog_common::test]
    async fn it_reports_the_founder_in_members() {
        let (_app, state, key) = fresh_repo("test-members-founder").await;

        let info = {
            let tonk = state.read().await;
            use dialog_repository::RepositoryExt as _;
            let repository: dialog_repository::Repository = tonk
                .profile
                .space(&key)
                .load()
                .perform(&tonk.operator)
                .await
                .expect("repo loads");
            super::build_repository_info(&tonk, &key, &repository).await
        };

        assert_eq!(info.members.len(), 1, "exactly the founder");
        let founder = &info.members[0];
        assert!(founder.is_self, "founder is the active profile");
        assert!(founder.invited_by.is_none(), "founder has no inviter");
        assert!(founder.name.is_some(), "founder is named");
    }

    /// All `Replica` rows on the profile meta branch (any kind), read
    /// through the reactor's cached profile handle — the same handle
    /// the Hub and the removal path use.
    async fn profile_replicas(state: &AppState) -> Vec<tonk_schema::Replica> {
        use dialog_query::{Output as _, Query, Term};
        let tonk = state.read().await;
        let meta = tonk
            .reactor
            .profile_repository()
            .branch(&tonk.active_branch)
            .acquire(&tonk.operator)
            .await
            .expect("profile meta acquires");
        meta.handle()
            .query()
            .select(Query::<tonk_schema::Replica> {
                this: Term::var("this"),
                subject: Term::var("subject"),
                profile: Term::var("profile"),
                kind: Term::var("kind"),
            })
            .perform(&tonk.operator)
            .try_vec()
            .await
            .expect("replica query")
    }

    /// Removing a space retracts its replica record from the profile
    /// meta branch and evicts the repo from the reactor cache (which is
    /// what drops it from the background sync sweep).
    #[dialog_common::test]
    async fn it_removes_a_space_from_the_profile_index() {
        use tonk_schema::prelude::DidExt as _;

        let (_app, state, key) = fresh_repo("test-remove-space").await;

        let subject: dialog_varsig::Did = {
            let tonk = state.read().await;
            use dialog_repository::RepositoryExt as _;
            let repository: dialog_repository::Repository = tonk
                .profile
                .space(&key)
                .load()
                .perform(&tonk.operator)
                .await
                .expect("repo loads");
            repository.did()
        };
        let recorded = profile_replicas(&state).await;
        assert!(
            recorded.iter().any(|r| r.subject.0 == subject.this()),
            "the fresh repo must be recorded before removal"
        );

        super::remove_space_inner(&state, &subject)
            .await
            .expect("remove succeeds");

        let remaining = profile_replicas(&state).await;
        assert!(
            !remaining.iter().any(|r| r.subject.0 == subject.this()),
            "the replica record must be gone after removal"
        );
        {
            let tonk = state.read().await;
            assert!(
                !tonk.reactor.repos().read().contains_key(&key),
                "the repo must be evicted from the reactor cache"
            );
        }

        // Idempotent: a repeated submit (e.g. a double-click before the
        // Hub row disappears) finds no replica record and no cached repo —
        // `remove_replica_from_profile`'s "nothing recorded" branch and a
        // no-op `evict` — and is a logged no-op, not an error.
        super::remove_space_inner(&state, &subject)
            .await
            .expect("a repeated remove is a no-op, not an error");
    }

    /// What was written to a space and not sent is not thrown away with it
    /// while the space waits for its move. One without a server, which could
    /// have sent nothing, goes as before.
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    #[dialog_common::test]
    async fn it_keeps_what_a_waiting_space_has_not_sent() {
        use crate::router::transact::tests::{serve_out_of_reach, space_of_an_earlier_release};

        let state = crate::router::command::tests::native::test_state().await;
        let space = space_of_an_earlier_release(&state).await;
        let waits = async || super::waits_to_be_moved(&*state.read().await, &space).await;
        assert!(!waits().await, "it has no server");
        serve_out_of_reach(&state, &space, "main").await;
        assert!(waits().await);
        let kept = super::remove_space_inner(&state, &space).await;
        assert!(kept.expect("it is removed"), "it is said to be kept");
        assert!(waits().await, "whoever joins again finds it as it was");
    }

    /// The self-replica (subject == profile) is refused: deleting the
    /// profile's own storage would take every space with it.
    #[dialog_common::test]
    async fn it_refuses_to_remove_the_self_replica() {
        use tonk_schema::prelude::DidExt as _;

        let (_app, state, _key) = fresh_repo("test-remove-self").await;

        // The harness never runs the worker boot path — and can't call
        // `bootstrap_profile`, whose library fetch needs a real
        // service-worker registration — so seed just the self-replica
        // record the assertion below expects, mirroring the bootstrap's
        // own transaction.
        {
            let tonk = state.read().await;
            let profile_did = tonk.profile.did();
            let replica = super::Replica::new(profile_did.clone(), profile_did);
            tonk.reactor
                .profile_repository()
                .branch(&tonk.active_branch)
                .transaction()
                .assert(replica.clone())
                .assert(replica.branch(super::PROFILE_BRANCH))
                .commit()
                .perform(&tonk.operator)
                .await
                .expect("seed self-replica");
            tonk.reactor.run_scheduled_polls(&tonk.operator).await;
        }

        let profile_did = {
            let tonk = state.read().await;
            tonk.profile.did()
        };
        super::remove_space_inner(&state, &profile_did)
            .await
            .expect_err("removing the self-replica must fail");

        let remaining = profile_replicas(&state).await;
        assert!(
            remaining.iter().any(|r| r.subject.0 == profile_did.this()),
            "the self-replica record must survive"
        );
    }

    /// Account replicas survive removal and fail the shared guard used by
    /// pause, invite, and other direct user-space controls.
    #[dialog_common::test]
    async fn it_refuses_user_space_controls_for_the_account_replica() {
        use dialog_credentials::Ed25519Signer;
        use dialog_varsig::Principal as _;
        use tonk_schema::prelude::DidExt as _;

        let (_app, state, _key) = fresh_repo("test-account-controls").await;
        let account = Ed25519Signer::import(&[74; 32]).await.unwrap().did();
        {
            let tonk = state.read().await;
            tonk.reactor
                .profile_repository()
                .branch(&tonk.active_branch)
                .transaction()
                .assert(super::Replica::account(tonk.profile.did(), account.clone()))
                .commit()
                .perform(&tonk.operator)
                .await
                .expect("seed account replica");
            tonk.reactor.run_scheduled_polls(&tonk.operator).await;

            super::require_real_space(&tonk, &account)
                .await
                .expect_err("account replica must fail the user-space guard");
        }

        super::remove_space_inner(&state, &account)
            .await
            .expect_err("account replica must not be removable");
        let remaining = profile_replicas(&state).await;
        assert!(
            remaining
                .iter()
                .any(|replica| replica.subject.0 == account.this()
                    && replica.kind == super::Replica::account_kind()),
            "the account replica must survive refused controls"
        );
    }

    /// Read the self member's stamped name off the space's content
    /// branch.
    async fn self_member_name(state: &AppState, key: &str) -> Option<String> {
        let tonk = state.read().await;
        use dialog_repository::RepositoryExt as _;
        let repository: dialog_repository::Repository = tonk
            .profile
            .space(key)
            .load()
            .perform(&tonk.operator)
            .await
            .expect("repo loads");
        let info = super::build_repository_info(&tonk, key, &repository).await;
        info.members
            .into_iter()
            .find(|m| m.is_self)
            .and_then(|m| m.name)
    }

    /// A `profile/rename` command persists the display-name override AND
    /// re-stamps the self member's `MemberName` on the current space.
    #[dialog_common::test]
    async fn it_persists_the_override_and_restamps_the_current_space() {
        let (_app, state, key) = fresh_repo_signed_out("test-profile-rename").await;

        // Drive the transient command through the real dispatcher, scoped
        // to the space's content branch — mirrors
        // `command::tests::it_dispatches_every_matched_command_in_a_batch`.
        // Profile origin: `profile/rename` is a profile-vocabulary
        // command (the FAB dispatches it routeless on the profile
        // branch); a space-branch dispatch is contained by design.
        let changes = sends(
            ":profile/rename",
            serde_json::json!({ "name": "brave-lynx" }),
        );
        crate::router::command::invoke_commands(
            &state,
            crate::router::CommandOrigin::default(),
            changes,
        )
        .await;

        // Override is on the profile meta branch.
        {
            let tonk = state.read().await;
            assert_eq!(
                crate::router::profile_name::resolve_display_name(&tonk).await,
                "brave-lynx",
                "the override is persisted on the profile meta branch",
            );
        }

        // The current space's roster now reads the re-stamped name.
        assert_eq!(
            self_member_name(&state, &key).await.as_deref(),
            Some("brave-lynx"),
            "the self member's MemberName is re-stamped on the space",
        );
    }

    /// A `profile/rename` re-stamps the self member's `MemberName` on
    /// EVERY space the profile belongs to, not just the one in focus when
    /// the rename was issued.
    #[dialog_common::test]
    async fn it_restamps_member_name_across_all_spaces() {
        let (app, state, key_a) = fresh_repo("rename-all-a").await;

        // A second space in the same profile/state. Both are created before
        // signing out, because creating one is exactly what the account gate
        // refuses afterwards.
        let key_b = {
            let response = app
                .clone()
                .oneshot(
                    Request::builder()
                        .uri("/api/repository/rename-all-b")
                        .method("PUT")
                        .header("content-type", "application/json")
                        .body(Body::from("{}"))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::CREATED);
            let body = axum::body::to_bytes(response.into_body(), usize::MAX)
                .await
                .unwrap();
            let info: RepositoryInfo = serde_json::from_slice(&body).unwrap();
            info.name
        };
        {
            let tonk = state.read().await;
            crate::router::account::detach_test_account(&tonk)
                .await
                .expect("the test account detaches");
        }

        // Rename from the profile branch, where the FAB dispatches it
        // routeless; a space-branch dispatch is contained by design.
        let changes = sends(
            ":profile/rename",
            serde_json::json!({ "name": "brave-lynx" }),
        );
        crate::router::command::invoke_commands(
            &state,
            crate::router::CommandOrigin::default(),
            changes,
        )
        .await;

        assert_eq!(
            self_member_name(&state, &key_a).await.as_deref(),
            Some("brave-lynx"),
            "the focused space's roster is restamped",
        );
        assert_eq!(
            self_member_name(&state, &key_b).await.as_deref(),
            Some("brave-lynx"),
            "the non-focused space's roster is also restamped",
        );
    }

    /// A rename fired from the FAB carries an EMPTY origin repo (it lands on
    /// the profile branch, not a space). The self-identity overlay
    /// (`state:self`) the topbar chip reads must still be re-stamped on the
    /// space — regression for a rename that persisted the name but left the
    /// chip stale because step 3 tried to acquire the empty-named origin repo.
    #[dialog_common::test]
    async fn it_stamps_the_self_identity_overlay_with_an_empty_origin() {
        use dialog_query::{Output as _, Query, Term};

        let (_app, state, key) = fresh_repo_signed_out("rename-empty-origin").await;

        // Realistic origin: a profile-branch rename command has no repo.
        let changes = sends(
            ":profile/rename",
            serde_json::json!({ "name": "brave-lynx" }),
        );
        crate::router::command::invoke_commands(
            &state,
            crate::router::CommandOrigin {
                repo: String::new(),
                branch: "main".to_string(),
                client: None,
            },
            changes,
        )
        .await;

        // The topbar chip's overlay on the space now carries the new name.
        let tonk = state.read().await;
        let session = tonk
            .reactor
            .repository(&key)
            .branch("main")
            .acquire(&tonk.operator)
            .await
            .unwrap();
        let entity: dialog_corpus::Entity = tonk_schema::Replica::SELF_STATE_HERE.parse().unwrap();
        let rows: Vec<tonk_schema::ProfileIdentity> = session
            .state
            .stack()
            .query()
            .select(Query::<tonk_schema::ProfileIdentity> {
                this: Term::from(entity),
                did: Term::var("did"),
                name: Term::var("name"),
            })
            .perform(&tonk.operator)
            .try_vec()
            .await
            .unwrap();

        assert_eq!(rows.len(), 1, "one state:self overlay row on the space");
        assert_eq!(
            rows[0].name.0, "brave-lynx",
            "the chip overlay reflects the new name despite the empty origin repo",
        );
    }

    /// An empty/whitespace name is a no-op: the prior name stands (a
    /// member can't blank their own name out).
    #[dialog_common::test]
    async fn it_ignores_a_whitespace_only_rename() {
        let (_app, state, key) = fresh_repo("test-profile-rename-empty").await;

        // The founder is already named at create time; capture it.
        let before = self_member_name(&state, &key)
            .await
            .expect("founder is named");

        // Profile origin, like the FAB's routeless dispatch; a
        // space-branch `profile/rename` is contained by design.
        let changes = sends(":profile/rename", serde_json::json!({ "name": "   " }));
        crate::router::command::invoke_commands(
            &state,
            crate::router::CommandOrigin::default(),
            changes,
        )
        .await;

        assert_eq!(
            self_member_name(&state, &key).await,
            Some(before),
            "a whitespace-only rename leaves the name unchanged",
        );
    }

    /// Put the library a space has in `main`.
    async fn seed(state: &AppState, repo: &str) {
        let tonk = state.read().await;
        let library = crate::router::library::document(super::library::SPACE);
        let library = library.await.unwrap();
        let branch = tonk.reactor.repository(repo).branch("main");
        crate::router::evaluate::write_on(&tonk, branch, library).await;
    }

    /// A `RepositoryConfiguration` that attaches an `origin` remote at
    /// `endpoint` and points `main` at `origin/main` — the shape the
    /// launchpad sends to make a `create_space` repo sync-capable.
    fn origin_config(endpoint: &str) -> RepositoryConfiguration {
        let address = SiteAddress::from(UcanAddress::new(endpoint));
        RepositoryConfiguration::default()
            .remote(
                "origin",
                // A remote an invite can embed has to name the relay its
                // revocations get published to, or the mint refuses it.
                RemoteConfiguration::new(address)
                    .revocation_url("https://relay.example.test/revocations".parse().unwrap()),
            )
            .branch(
                "main",
                BranchConfiguration::default().upstream("origin", "main"),
            )
    }

    /// POST a remote-attach config to `repo` and decode the resulting
    /// `RepositoryInfo`.
    async fn attach(app: &Router, repo: &str, config: &RepositoryConfiguration) -> RepositoryInfo {
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(format!("/api/repository/{repo}/remote"))
                    .method("POST")
                    .header("content-type", "application/json")
                    .body(Body::from(serde_json::to_vec(config).unwrap()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            response.status(),
            StatusCode::OK,
            "attach should return 200"
        );
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        serde_json::from_slice(&body).unwrap_or_else(|e| panic!("decode RepositoryInfo: {e}"))
    }

    /// Attaching the access-service remote to an existing, remote-less
    /// repo wires `origin` and points `main` at `origin/main`.
    #[dialog_common::test]
    async fn it_attaches_a_remote_and_tracks_main() {
        let (app, _state, repo) = fresh_repo("test-attach-remote").await;
        let repo = repo.as_str();

        let info = attach(&app, repo, &origin_config("https://example.test/ucan/")).await;

        assert!(
            info.remote.contains_key("origin"),
            "attach must register the origin remote; got {:?}",
            info.remote.keys().collect::<Vec<_>>(),
        );
        let main = info
            .branch
            .get("main")
            .expect("attach must surface the main branch");
        let upstream = main
            .upstream
            .as_ref()
            .expect("main must have an upstream after attach");
        assert_eq!(upstream.remote, "origin");
        assert_eq!(upstream.branch, "main");
    }

    /// Attach is idempotent: a second call on an already-wired repo
    /// succeeds and leaves a single `origin` still tracking
    /// `origin/main` (no duplicate-remote error, no reset).
    #[dialog_common::test]
    async fn it_attaches_remote_idempotently() {
        let (app, _state, repo) = fresh_repo("test-attach-remote-idempotent").await;
        let repo = repo.as_str();
        let config = origin_config("https://example.test/ucan/");

        attach(&app, repo, &config).await;
        let info = attach(&app, repo, &config).await;

        assert!(info.remote.contains_key("origin"));
        let upstream = info
            .branch
            .get("main")
            .and_then(|b| b.upstream.as_ref())
            .expect("main must still track an upstream after a second attach");
        assert_eq!(upstream.remote, "origin");
        assert_eq!(upstream.branch, "main");
    }

    /// After attach, a minted invite names the endpoint — the whole
    /// point of the opt-in remote, so `tonk join` has something to
    /// pull from. It rides inside the signed chain's `home.address`
    /// meta, not a `remote=` URL parameter.
    #[dialog_common::test]
    async fn it_mints_an_invite_with_a_remote_after_attach() {
        let (app, _state, repo) = fresh_repo("test-attach-then-invite").await;
        let repo = repo.as_str();

        attach(&app, repo, &origin_config("https://example.test/ucan/")).await;

        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(format!("/api/repository/{repo}/invite"))
                    .method("POST")
                    .header("content-type", "application/json")
                    // The link's prefix comes from the request origin, which
                    // the browser-to-axum conversion stamps on every real
                    // request; a hand-built one has to supply it.
                    .extension(
                        crate::axum::RequestOrigin::parse("https://local.example/invite")
                            .expect("valid origin"),
                    )
                    .body(Body::from("{}"))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            response.status(),
            StatusCode::OK,
            "invite mint should succeed"
        );
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let invite: CreateInviteResponse =
            serde_json::from_slice(&body).unwrap_or_else(|e| panic!("decode invite: {e}"));

        assert!(
            !invite.url().query_pairs().any(|(key, _)| key == "remote"),
            "the endpoint rides inside the signed chain, not the URL; url was {}",
            invite.url(),
        );
        let parsed = tonk_invite::Invite::parse_url(invite.url().as_str())
            .await
            .expect("minted invite URL parses");
        assert_eq!(
            parsed.remote_url.map(String::from).as_deref(),
            Some("https://example.test/ucan/"),
            "the chain's home.address must name the attached endpoint",
        );
    }

    /// Regression: the reactor caches a branch handle the first time it's
    /// touched — e.g. when the standard library is seeded — capturing its
    /// `upstream` cell *before* any remote is attached. Attaching a remote
    /// later sets the upstream on a freshly loaded handle; the cached
    /// handle must be reconciled, or sync (which reads through the cache)
    /// fails with `BranchHasNoUpstream` even though the upstream is durable.
    #[dialog_common::test]
    async fn it_reconciles_the_cached_branch_handle_after_attach() {
        let (app, state, repo) = fresh_repo("test-attach-refreshes-cache").await;
        let repo = repo.as_str();

        // Seed through the reactor so `main` is cached with no upstream —
        // the state real space creation leaves behind before sync is on.
        seed(&state, repo).await;

        attach(&app, repo, &origin_config("https://example.test/ucan/")).await;

        // The cached handle that sync reads must now report the upstream.
        let guard = state.read().await;
        let session = guard
            .reactor
            .repository(repo)
            .branch("main")
            .acquire(&guard.operator)
            .await
            .expect("acquire cached main");
        let upstream = tonk_account::peer::upstream(session.handle())
            .expect("cached main must report the upstream after attach");
        assert!(
            crate::router::remotes::tracks(&guard, repo, session.handle(), "origin", "main").await,
            "cached main must track origin/main, got {upstream:?}",
        );
    }

    /// Reconciling the cached handle refreshes it IN PLACE, so everything
    /// hanging off the `BranchState` — live subscriptions AND the session
    /// overlay — survives. An earlier version opened a fresh handle and
    /// swapped it in: the swap adopted subscriptions but a fresh open
    /// mints an empty overlay, so a tab's `:tonk/site` stamp vanished the
    /// moment the share flow wired a remote and the space view sat on its
    /// placeholder dot indefinitely.
    #[dialog_common::test]
    async fn it_keeps_subscriptions_and_overlay_when_refreshing_a_branch() {
        use std::sync::Arc;

        use dialog_query::{ConceptQuery, Query};
        use tonk_schema::meta::{Name, name::Referent};

        let (app, state, repo) = fresh_repo("test-attach-keeps-subscriptions").await;
        let repo = repo.as_str();
        seed(&state, repo).await;

        // Register a subscription on the cached `main` and note which
        // `BranchState` it landed on. Hold the subscriber so its receiver
        // (and the paired sender in the state) stays connected.
        let mut subscriber;
        let before_ptr;
        {
            let guard = state.read().await;
            let session = guard
                .reactor
                .repository(repo)
                .branch("main")
                .acquire(&guard.operator)
                .await
                .expect("acquire cached main");
            subscriber = session.subscribe(ConceptQuery::from(Query::<Name>::default()), None, 0);
            before_ptr = Arc::as_ptr(&session.state);
        }
        // Drain whatever subscribing itself delivered, so anything that
        // arrives next can only be a later write's doing.
        while subscriber.try_recv().is_ok() {}

        // An ephemeral session fact — the kind a tab's `:tonk/site` stamp
        // or the sync status is made of. It must survive the refresh.
        {
            let guard = state.read().await;
            guard
                .reactor
                .repository(repo)
                .branch("main")
                .overlay()
                .assert(Name {
                    this: "id:overlay-survivor".parse().expect("entity"),
                    entity: Referent("id:overlay-target".parse().expect("entity")),
                })
                .write()
                .perform(&guard.operator)
                .await
                .expect("overlay write");
            guard.reactor.run_scheduled_polls(&guard.operator).await;
        }
        assert!(
            subscriber.try_recv().is_ok(),
            "the overlay write must reach the live subscriber",
        );
        while subscriber.try_recv().is_ok() {}

        attach(&app, repo, &origin_config("https://example.test/ucan/")).await;

        let guard = state.read().await;
        let session = guard
            .reactor
            .repository(repo)
            .branch("main")
            .acquire(&guard.operator)
            .await
            .expect("re-acquire main");
        assert!(
            std::ptr::eq(before_ptr, Arc::as_ptr(&session.state)),
            "refresh must keep the cached BranchState, not swap it",
        );
        assert_eq!(
            session.state.subscriptions_held(),
            1,
            "the live subscription must survive the refresh",
        );
        // The refreshed handle must still track the wired upstream…
        assert!(
            tonk_account::peer::upstream(&session.state.branch).is_some(),
            "the in-place refresh must pick up the wired upstream",
        );
        // …and still fold the session overlay: a fresh subscriber's
        // snapshot carries the ephemeral fact. Before the in-place
        // refresh this was the share-flow regression — the swapped-in
        // handle's empty overlay silently dropped every session fact.
        let mut fresh = session.subscribe(ConceptQuery::from(Query::<Name>::default()), None, 0);
        // A new subscriber is Pending until a poll serves its snapshot;
        // drive one the way the request dispatcher would.
        guard.reactor.schedule_poll(Arc::clone(&session.state));
        guard.reactor.run_scheduled_polls(&guard.operator).await;
        let mut snapshot = Vec::new();
        while let Ok(bytes) = fresh.try_recv() {
            snapshot.extend_from_slice(&bytes);
        }
        let snapshot = String::from_utf8_lossy(&snapshot);
        assert!(
            snapshot.contains("overlay-survivor"),
            "the session overlay must survive the refresh; snapshot: {snapshot}",
        );
        drop(fresh);
        drop(subscriber);
    }

    /// Creating a repository records its creator as a member on the
    /// repo's content branch, stamped with the founder role.
    #[dialog_common::test]
    async fn it_records_the_founder_membership_on_create() {
        let (_app, state, key) = fresh_repo("test-founder-membership").await;

        let memberships = crate::router::tests::content_memberships(&state, &key).await;
        // Keyed on the local root, not the device that created it, so the
        // row converges across every device holding the same root.
        let (root_entity, device_entity) = {
            let guard = state.read().await;
            use tonk_schema::prelude::DidExt as _;
            (
                crate::router::identity::root_did(&guard)
                    .await
                    .expect("the test profile has a local root")
                    .this(),
                guard.profile.did().this(),
            )
        };
        // Every create mints a fresh routing key, so the repo is brand
        // new: exactly the founder's membership.
        assert_eq!(memberships.len(), 1, "exactly the founder membership");
        assert_eq!(memberships[0].member.0, root_entity);
        assert_ne!(
            memberships[0].member.0, device_entity,
            "no device-keyed row was written",
        );

        // The creator's membership is stamped `founder`.
        let roles = crate::router::tests::content_member_roles(&state, &key).await;
        let role = roles
            .iter()
            .find(|r| r.this == *memberships[0].this())
            .expect("founder role stamped on create");
        assert_eq!(role.role.0.to_string(), tonk_schema::MemberRole::FOUNDER);
    }

    /// Creating a space stamps who founded it and when, onto the
    /// account-directory entity the Hub renders.
    #[dialog_common::test]
    async fn it_stamps_space_founding_on_create() {
        use dialog_query::{Output as _, Query, Term};
        use dialog_varsig::Did;
        use tonk_schema::prelude::DidExt as _;

        let (_app, state, key) = fresh_repo("test-space-founding").await;

        let guard = state.read().await;
        let subject: Did = key.parse().expect("the repository is named by its DID");
        let profile_entity = guard.profile.did().this();

        let branch = guard
            .reactor
            .profile_repository()
            .branch(&guard.active_branch)
            .acquire(&guard.operator)
            .await
            .expect("profile branch opens");
        let rows: Vec<tonk_schema::SpaceFounded> = branch
            .handle()
            .query()
            .select(Query::<tonk_schema::SpaceFounded> {
                this: Term::from(subject.this()),
                founded_at: Term::var("founded_at"),
                founded_by: Term::var("founded_by"),
            })
            .perform(&guard.operator)
            .try_vec()
            .await
            .expect("founding query runs");

        assert_eq!(rows.len(), 1, "exactly one founding stamp");
        assert_eq!(
            rows[0].founded_by.0, profile_entity,
            "the founding device is recorded, not just the account",
        );
        assert!(rows[0].founded_at.0 > 0, "a real timestamp");
    }

    /// Creating a repository names the creator on the content branch.
    #[dialog_common::test]
    async fn it_records_the_founder_name_on_create() {
        let (_app, state, key) = fresh_repo("test-founder-name").await;

        let names = crate::router::tests::content_member_names(&state, &key).await;
        let memberships = crate::router::tests::content_memberships(&state, &key).await;
        assert_eq!(names.len(), 1, "exactly the founder's name");
        assert_eq!(names[0].this, memberships[0].this);
        assert!(!names[0].name.0.is_empty(), "a non-empty display name");
    }

    /// A member who arrived through an invite can mint the next invite from
    /// the FABB. The visible failure is a timeout, but the boundary that must
    /// answer is the routeless `:tonk/invite` dispatch: it has to resolve the
    /// joined repository and delegate from the authority accepted at join.
    #[dialog_common::test]
    async fn it_mints_from_the_fabb_after_joining_a_space() {
        let (app, state, _lsp) = api_router_with_state(test_state().await);
        let (url, key) = crate::router::join::tests::handcrafted_invite_url(121, 122).await;
        assert_eq!(
            crate::router::join::tests::post_join(&app, &url).await,
            StatusCode::CREATED,
            "the member first joins the space",
        );

        let _ = post_remote(&app, &key, "https://sync.example.test/ucan/", None).await;
        let subject: dialog_varsig::Did = key.parse().expect("joined subject DID");
        {
            let tonk = state.read().await;
            assert!(
                !crate::router::customer::space_provider_recorded(&tonk, &subject).await,
                "joining does not make this account the provider",
            );
            super::provision_space_consumer(&tonk, &subject)
                .await
                .expect("joined authority must leave provisioning with the existing provider");
        }
        let before = content_invitations(&state, &key).await.len();

        crate::router::command::invoke_commands(
            &state,
            crate::router::CommandOrigin::default(),
            sends(
                ":tonk/invite",
                serde_json::json!({ "time": 1.0, "space": subject.as_str() }),
            ),
        )
        .await;

        assert_eq!(
            content_invitations(&state, &key).await.len(),
            before + 1,
            "the joined member's FABB share must mint a fresh invitation",
        );
        assert!(
            share_blocked_rows(&state, &key).await.is_empty(),
            "a joined member's valid authority must not be reported as a refused share",
        );
    }

    /// Direct owned authority must still reach provisioning, at the
    /// service the account syncs with, rather than being treated as
    /// already served. The service refuses here, and that refusal is what
    /// comes back.
    #[dialog_common::test]
    async fn it_requires_provisioning_for_owned_space_authority() {
        let (_app, state, key) = fresh_repo("owned-space-provisioning").await;
        let tonk = state.read().await;
        let subject = key.parse().unwrap();
        let prefix = super::space_root_prefix(&tonk, &subject).await.unwrap();
        assert_eq!(prefix.proofs().count(), 1);

        let calls = js_sys::Array::new();
        let _calls =
            crate::router::tests::GlobalPropertyGuard::replace("__tonkProviderCalls", &calls);
        let fetch = js_sys::Function::new_with_args(
            "request",
            "globalThis.__tonkProviderCalls.push(request.url);
             return Promise.resolve(new Response(
                 JSON.stringify({ error: { code: 'UnknownCustomer', message: 'no such customer' } }),
                 { status: 404, headers: { 'content-type': 'application/json' } }));",
        );
        let _fetch = crate::router::tests::GlobalPropertyGuard::replace("fetch", fetch.as_ref());

        let error = super::provision_space_consumer(&tonk, &subject)
            .await
            .expect_err("owned authority must still attempt provisioning");
        assert!(
            matches!(error, crate::TonkWorkerError::Upstream { ref code, .. } if code.as_deref() == Some("UnknownCustomer")),
            "expected the service's refusal, got {error}",
        );
        assert_eq!(
            calls
                .iter()
                .map(|call| call.as_string().unwrap())
                .collect::<Vec<_>>(),
            [crate::router::account::TEST_ACCOUNT_REMOTE]
        );
    }

    /// Dispatching a `:tonk/invite` command clears the overlay (to rotate
    /// the credential) but MUST re-stamp `state:self` so the topbar chip
    /// retains the member's identity data. Without the re-stamp the chip
    /// goes blank until the next sync_status poll (~20 s).
    #[dialog_common::test]
    async fn it_restamps_state_self_after_invite_clears_the_overlay() {
        use dialog_query::{Output as _, Query, Term};

        let (app, state, key) = fresh_repo("test-invite-restamps-self").await;

        // Attach a remote first — `run_invite` refuses to mint (and never
        // reaches the credential overlay write this test exercises) against
        // a repo whose `main` has no upstream.
        let config = RepositoryConfiguration::default()
            .remote(
                "origin",
                RemoteConfiguration::new(SiteAddress::from(UcanAddress::new(
                    "https://sync.example.test/ucan/",
                ))),
            )
            .branch(
                "main",
                BranchConfiguration::default().upstream("origin", "main"),
            );
        let attach = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(format!("/api/repository/{key}/remote"))
                    .method("POST")
                    .header("content-type", "application/json")
                    .body(Body::from(serde_json::to_vec(&config).unwrap()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            attach.status(),
            StatusCode::OK,
            "remote attach should succeed"
        );

        // Prime state:self so we have something to lose.
        {
            let tonk = state.read().await;
            crate::router::sync::publish_self_identity(&tonk, &key, "main").await;
        }

        // Drive the invite command through the real dispatcher — same path
        // the share modal takes.
        let changes = sends(":tonk/invite", serde_json::json!({ "time": 1.0 }));
        crate::router::command::invoke_commands(
            &state,
            crate::router::CommandOrigin {
                repo: key.clone(),
                branch: "main".to_string(),
                client: None,
            },
            changes,
        )
        .await;

        // state:self must still be present on the overlay after run_invite's
        // clear_overlay + re-stamp sequence.
        let tonk = state.read().await;
        let session = tonk
            .reactor
            .repository(&key)
            .branch("main")
            .acquire(&tonk.operator)
            .await
            .expect("acquire main");

        let entity: dialog_corpus::Entity = tonk_schema::Replica::SELF_STATE_HERE.parse().unwrap();
        let rows: Vec<tonk_schema::ProfileIdentity> = session
            .state
            .stack()
            .query()
            .select(Query::<tonk_schema::ProfileIdentity> {
                this: Term::from(entity),
                did: Term::var("did"),
                name: Term::var("name"),
            })
            .perform(&tonk.operator)
            .try_vec()
            .await
            .unwrap();

        assert_eq!(
            rows.len(),
            1,
            "state:self must be re-stamped after invite clears the overlay",
        );
    }

    /// The refusal class follows the account's registration state.
    ///
    /// Same space, same missing upstream, three different remedies: an
    /// account that is served can attach one, an enrolled account is
    /// waiting on its email, and an unregistered one has to register.
    #[dialog_common::test]
    async fn it_names_the_refusal_by_registration_state() {
        use crate::router::create_invite::{RemoteRefusal, explain_refusal};
        use tonk_account::customer::CustomerStatus;

        let (_app, state, _key) = fresh_repo("test-refusal-by-state").await;
        let tonk = state.read().await;

        assert_eq!(
            explain_refusal(&tonk, RemoteRefusal::NotSynced)
                .await
                .code(),
            "needs-account",
            "nothing registered, so the remedy is to register",
        );

        crate::router::customer::record_test_customer(&tonk, CustomerStatus::Registered)
            .await
            .expect("the customer records");
        assert_eq!(
            explain_refusal(&tonk, RemoteRefusal::NotSynced)
                .await
                .code(),
            "needs-activation",
            "enrolled but unconfirmed: the remedy is in the inbox",
        );

        crate::router::customer::record_test_customer(&tonk, CustomerStatus::Active)
            .await
            .expect("the customer records");
        assert_eq!(
            explain_refusal(&tonk, RemoteRefusal::NotSynced)
                .await
                .code(),
            "not-synced",
            "served, so attaching a remote is the remedy after all",
        );

        // A refusal that already knows its cause is left alone.
        assert_eq!(
            explain_refusal(&tonk, RemoteRefusal::UnshareableRemote)
                .await
                .code(),
            "unshareable-remote",
        );
    }

    /// A share click on a space with no upstream mints nothing and leaves a
    /// refusal on the overlay instead.
    ///
    /// The class says WHY there is no upstream. This profile has never
    /// registered, so there is no provider to attach one to and the
    /// remedy is to register — not "turn on sync", which would offer an
    /// attach with nothing to attach to.
    #[dialog_common::test]
    async fn it_refuses_to_mint_without_a_remote() {
        let (app, state, _lsp) = api_router_with_state(test_state().await);
        let key = put_repo(&app, "test-refuse-mint").await;

        run_invite_with_time(&state, &key, 1234.0).await;

        let blocked = share_blocked_rows(&state, &key).await;
        assert_eq!(blocked.len(), 1, "one refusal recorded");
        assert_eq!(blocked[0].0, "needs-account");
        assert_eq!(blocked[0].2, 1234.0, "echoes the command's timestamp");

        let invitations = content_invitations(&state, &key).await;
        assert!(
            invitations.is_empty(),
            "a refused mint records no invitation"
        );
    }

    /// The command path is what the FABB drives. It must answer a raced or
    /// stale share click with an account refusal and mint no authority.
    #[dialog_common::test]
    async fn it_refuses_to_mint_without_an_attached_account() {
        let (app, state, key) = fresh_repo_signed_out("test-account-required-mint").await;
        let _ = post_remote(&app, &key, "https://access.example.test/ucan/", None).await;

        run_invite_with_time(&state, &key, 4321.0).await;

        let blocked = share_blocked_rows(&state, &key).await;
        assert_eq!(blocked.len(), 1, "one refusal recorded");
        assert_eq!(
            blocked[0].0,
            tonk_worker_api::share::BLOCKED_ACCOUNT_REQUIRED
        );
        assert_eq!(
            blocked[0].1,
            "Create an account or log in before sharing this space."
        );
        assert_eq!(blocked[0].2, 4321.0, "echoes the command's timestamp");
        assert!(
            content_invitations(&state, &key).await.is_empty(),
            "an unattached profile records no invitation"
        );
    }

    /// A refusal reaches the share control where it listens: profile main.
    ///
    /// The control reads every share fact through one routing context,
    /// profile main. With the refusal only on the space, a signed-out
    /// copy-link click in the space bar waited out its 15-second timeout and
    /// said "couldn't copy" instead of asking the person to sign in.
    #[dialog_common::test]
    async fn it_publishes_the_refusal_where_the_share_control_reads() {
        let (_app, state, key) = fresh_repo_signed_out("test-refusal-on-profile").await;

        run_invite_with_time(&state, &key, 5678.0).await;

        let blocked = profile_share_blocked_rows(&state).await;
        assert_eq!(blocked.len(), 1, "one refusal on profile main: {blocked:?}");
        assert_eq!(
            blocked[0].0,
            tonk_worker_api::share::BLOCKED_ACCOUNT_REQUIRED
        );
        assert_eq!(blocked[0].2, 5678.0, "echoes the command's timestamp");
    }

    /// POST a remote config to `key`, exactly as the topbar and the share
    /// prompt's confirm do. Unlike [`attach_remote`] it names no relay
    /// unless asked, so a test can produce the pre-in-band-revocation shape:
    /// a space that syncs but cannot mint.
    async fn post_remote(
        app: &Router,
        key: &str,
        endpoint: &str,
        relay: Option<&str>,
    ) -> RepositoryInfo {
        use dialog_remote_ucan::UcanAddress;

        let mut remote = RemoteConfiguration::new(SiteAddress::from(UcanAddress::new(endpoint)));
        if let Some(relay) = relay {
            remote = remote.revocation_url(relay.parse().unwrap());
        }
        let config = RepositoryConfiguration::default()
            .remote("origin", remote)
            .branch(
                "main",
                BranchConfiguration::default().upstream("origin", "main"),
            );
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(format!("/api/repository/{key}/remote"))
                    .method("POST")
                    .header("content-type", "application/json")
                    .body(Body::from(serde_json::to_vec(&config).unwrap()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK, "remote attach succeeds");
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        serde_json::from_slice(&body).unwrap()
    }

    /// A second attach does not repoint a remote that is already there.
    ///
    /// The share prompt builds its endpoint from the page's origin, which
    /// need not be the origin the space actually syncs through, and dialog
    /// leaves an existing remote as-is — so the meta mirror has to keep
    /// describing the remote that is really there rather than adopting the
    /// caller's.
    ///
    /// This used to also assert that a remote carrying no revocation relay
    /// refused the mint. Revocations travel in-band on `/ucan/` now, so
    /// there is no relay to be missing and nothing produces that refusal;
    /// minting without one is the ordinary case, asserted here.
    #[dialog_common::test]
    async fn it_does_not_repoint_a_remote_that_is_already_attached() {
        let (app, state, _lsp) = api_router_with_state(test_state().await);
        let key = put_repo(&app, "test-relay-repair").await;
        let _ = post_remote(&app, &key, "https://access.example.test/ucan/", None).await;

        run_invite_with_time(&state, &key, 11.0).await;

        assert!(
            share_blocked_rows(&state, &key).await.is_empty(),
            "a remote without a relay is no longer a refusal",
        );
        assert_eq!(
            content_invitations(&state, &key).await.len(),
            1,
            "so the mint records its invitation",
        );

        let info = post_remote(
            &app,
            &key,
            "https://a-different-origin.example.test/ucan/",
            None,
        )
        .await;

        let address = serde_json::to_string(&info.remote["origin"].address).unwrap();
        assert!(
            address.contains("https://access.example.test/ucan/"),
            "a second attach must not repoint the remote, got {address}",
        );
    }

    /// The account sweep's eligibility boundary is "no remote at all", not
    /// merely "main has no upstream". Any existing remote may represent a
    /// non-default or partially configured deployment and must be preserved.
    #[dialog_common::test]
    async fn it_does_not_auto_attach_over_any_existing_remote() {
        use dialog_repository::RepositoryExt as _;

        let (app, state, repo) = fresh_repo("test-account-reconcile-preserves-remote").await;
        let _ = post_remote(&app, &repo, "https://existing.example.test/ucan/", None).await;

        let tonk = state.read().await;
        assert!(
            !super::attach_account_remote_if_local(
                &tonk,
                &repo,
                "https://account.example.test/ucan/",
            )
            .await
            .unwrap(),
            "a repository with any remote is ineligible for automatic attachment",
        );
        let repository: dialog_repository::Repository = tonk
            .profile
            .space(&repo)
            .load()
            .perform(&tonk.operator)
            .await
            .unwrap();
        let info = super::build_repository_info(&tonk, &repo, &repository).await;
        let address = serde_json::to_string(&info.remote["origin"].address).unwrap();
        assert!(
            address.contains("https://existing.example.test/ucan/"),
            "the existing remote must survive account reconciliation: {address}",
        );
    }

    /// Drive `run_invite` with a fixed timestamp, the way a `:tonk/invite`
    /// transient would.
    async fn run_invite_with_time(state: &AppState, repo: &str, time: f64) {
        let env =
            crate::router::CommandEnv::new(state.clone(), crate::router::CommandOrigin::default());
        let _ = super::run_invite(&env, repo, time).await;
    }

    /// Read back every `ShareBlocked` row on profile main (overlay
    /// included) as `(blocked, detail, time)`.
    async fn profile_share_blocked_rows(state: &AppState) -> Vec<(String, String, f64)> {
        use dialog_query::{Output as _, Term};
        use tonk_schema::command::ShareBlocked;

        let tonk = state.read().await;
        let main = tonk
            .reactor
            .profile_repository()
            .branch(&tonk.active_branch)
            .acquire(&tonk.operator)
            .await
            .expect("profile main opens");
        let rows: Vec<ShareBlocked> = main
            .state
            .stack()
            .query()
            .select(dialog_query::Query::<ShareBlocked> {
                this: Term::var("this"),
                blocked: Term::var("blocked"),
                detail: Term::var("detail"),
                time: Term::var("time"),
            })
            .perform(&tonk.operator)
            .try_vec()
            .await
            .expect("share-blocked query");
        rows.into_iter()
            .map(|row| (row.blocked.0, row.detail.0, row.time.0))
            .collect()
    }

    /// Read back every `ShareBlocked` row on the repo's content branch overlay
    /// as `(blocked, detail, time)`.
    async fn share_blocked_rows(state: &AppState, repo: &str) -> Vec<(String, String, f64)> {
        use dialog_query::{Output as _, Term};
        use tonk_schema::command::ShareBlocked;

        let tonk = state.read().await;
        let branch = tonk
            .reactor
            .repository(repo)
            .branch(super::CONTENT_BRANCH)
            .acquire(&tonk.operator)
            .await
            .expect("content branch opens");
        let rows: Vec<ShareBlocked> = branch
            .state
            .stack()
            .query()
            .select(dialog_query::Query::<ShareBlocked> {
                this: Term::var("this"),
                blocked: Term::var("blocked"),
                detail: Term::var("detail"),
                time: Term::var("time"),
            })
            .perform(&tonk.operator)
            .try_vec()
            .await
            .expect("share-blocked query");
        rows.into_iter()
            .map(|row| (row.blocked.0, row.detail.0, row.time.0))
            .collect()
    }

    /// Attaching a remote through the command targets the EXISTING space. The
    /// `space/enable-sync` command in `core.clj` shares `CreateSpace`'s trigger
    /// attribute and so mints a new space instead; this guards against that.
    #[dialog_common::test]
    async fn it_attaches_the_remote_to_the_existing_space() {
        let (app, state, _lsp) = api_router_with_state(test_state().await);
        let (key, subject) = put_repo_info(&app, "test-enable-sync").await;
        let before = existing_space_labels(&state).await.len();

        dispatch_enable_sync(&state, &subject, "https://example.test/ucan/", false, 1.0).await;

        assert_eq!(
            existing_space_labels(&state).await.len(),
            before,
            "no new space was created"
        );
        assert!(
            has_remote_upstream(&state, &key).await,
            "the existing space now tracks origin/main"
        );
    }

    /// A space created while the customer is not `Active` wires no
    /// remote, even though an account exists.
    ///
    /// A device has an account from first boot (the onboarding account),
    /// so "an account exists" says nothing about whether the access
    /// service will serve this subject. Until the user enrols and
    /// confirms an email, `/provider/add` refuses and a wired upstream
    /// would answer `subject is provisioned by an active customer (the
    /// subject is not provisioned)` on every presign. The space is
    /// local-only by design; the share button attaches sync later.
    #[dialog_common::test]
    async fn it_creates_a_space_local_only_before_the_customer_is_active() {
        let (app, state, key) = fresh_repo("test-inactive-no-remote").await;
        {
            let tonk = state.read().await;
            crate::router::customer::record_test_customer(
                &tonk,
                tonk_account::customer::CustomerStatus::Registered,
            )
            .await
            .expect("the customer record saves");
        }
        let _ = &app;

        assert!(
            !has_remote_upstream(&state, &key).await,
            "a space created before activation must track no upstream",
        );
    }

    /// The gate reads what the account actually proved, not merely that
    /// one exists: enrolled-but-unconfirmed is as unservable as no
    /// registration at all.
    ///
    /// One account per state, because the facts are monotone — an
    /// activation is never unmade by a later enrollment answer, which is
    /// the race the three-fact shape exists to prevent. Reusing one
    /// account across states would assert the opposite.
    #[dialog_common::test]
    async fn it_treats_an_enrolled_but_unconfirmed_customer_as_inactive() {
        use tonk_account::customer::CustomerStatus;

        let (_app, registered, _k1) = fresh_repo("test-registered-inactive").await;
        {
            let tonk = registered.read().await;
            crate::router::customer::record_test_customer(&tonk, CustomerStatus::Registered)
                .await
                .expect("the customer record saves");
            assert!(
                !crate::router::customer::is_active(&tonk).await,
                "a Registered customer awaits email activation and is not servable",
            );
        }

        let (_app, suspended, _k2) = fresh_repo("test-suspended-inactive").await;
        {
            let tonk = suspended.read().await;
            crate::router::customer::record_test_customer(&tonk, CustomerStatus::Suspended)
                .await
                .expect("the customer record saves");
            assert!(
                !crate::router::customer::is_active(&tonk).await,
                "a Suspended customer is not servable",
            );
        }

        let (_app, active, _k3) = fresh_repo("test-active-servable").await;
        {
            let tonk = active.read().await;
            crate::router::customer::record_test_customer(&tonk, CustomerStatus::Active)
                .await
                .expect("the customer record saves");
            assert!(
                crate::router::customer::is_active(&tonk).await,
                "an Active customer is the one state the service serves",
            );
        }
    }

    /// The account's provider is read from the registration fact, so
    /// every device on the account attaches spaces to the same one.
    ///
    /// It used to be re-derived per call site — from the signed account
    /// descriptor in the worker, and from `https://{origin}/ucan/` in the
    /// page's hidden form field — so two paths could disagree about
    /// where a space syncs. Recording it where registration happens is
    /// what makes that one answer.
    #[dialog_common::test]
    async fn it_reads_the_provider_from_the_registration_fact() {
        let (_app, state, _key) = fresh_repo("test-recorded-remote").await;

        let tonk = state.read().await;
        assert!(
            crate::router::customer::provider_address(&tonk)
                .await
                .is_none(),
            "an account that never registered records no provider",
        );

        crate::router::customer::record_test_customer(
            &tonk,
            tonk_account::customer::CustomerStatus::Active,
        )
        .await
        .expect("the customer record saves");

        assert_eq!(
            crate::router::customer::provider_address(&tonk)
                .await
                .as_deref(),
            Some("https://example.test/ucan/"),
            "the provider registration recorded is what attach paths read",
        );
    }

    /// Recording an enrollment with no provider must not make the
    /// registration fact unreadable.
    ///
    /// A concept resolves only when every field is present, so writing
    /// `provider` as an empty string risks asserting nothing for it and
    /// dropping the whole row — which reads back as "never registered"
    /// however many times the status is written afterwards.
    #[dialog_common::test]
    async fn it_reads_a_registration_recorded_without_a_provider() {
        use crate::router::customer::{Registration, record_customer_status, registration};
        use tonk_account::customer::CustomerStatus;

        let (_app, state, _key) = fresh_repo("test-empty-provider-row").await;
        let tonk = state.read().await;

        record_customer_status(&tonk, CustomerStatus::Registered, "who@example.test", None)
            .await
            .expect("the status records");
        assert_eq!(
            registration(&tonk).await,
            Registration::AwaitingActivation {
                email: "who@example.test".to_owned(),
            },
            "a registration recorded before activation must still read back",
        );

        // And the later activation write must be visible through it.
        record_customer_status(
            &tonk,
            CustomerStatus::Active,
            "who@example.test",
            Some("https://hub.test/ucan/"),
        )
        .await
        .expect("the status records");
        assert_eq!(
            registration(&tonk).await,
            Registration::Served {
                provider: "https://hub.test/ucan/".to_owned(),
            },
            "activation must promote the row a provider-less write created",
        );
    }

    /// Activation carries its provider, so "active with no address"
    /// cannot arise.
    ///
    /// The old shape wrote a status string and an address as separate
    /// fields, so a space created between the two writes came up
    /// local-only and the user was told to confirm an email they had
    /// already confirmed. `:account/active` carries both or neither:
    /// there is no in-between to fall into.
    #[dialog_common::test]
    async fn it_records_no_activation_without_a_provider_to_serve_from() {
        use crate::router::customer::{
            Registration, is_active, record_customer_status, registration,
        };
        use tonk_account::customer::CustomerStatus;

        let (_app, state, _key) = fresh_repo("test-active-no-provider").await;
        let tonk = state.read().await;

        // An activation answer that names no provider records the
        // registration and withholds the activation, rather than
        // claiming served with nowhere to serve from.
        record_customer_status(&tonk, CustomerStatus::Active, "who@example.test", None)
            .await
            .expect("the status records");

        assert!(
            matches!(
                registration(&tonk).await,
                Registration::AwaitingActivation { .. }
            ),
            "no provider means nothing was activated",
        );
        assert!(!is_active(&tonk).await);

        // The answer that names one activates.
        record_customer_status(
            &tonk,
            CustomerStatus::Active,
            "who@example.test",
            Some("https://service.example/ucan/"),
        )
        .await
        .expect("the status records");

        assert!(
            matches!(registration(&tonk).await, Registration::Served { .. }),
            "an activation with a provider is served",
        );
        assert!(is_active(&tonk).await);
    }

    /// Registration reads as one of four states, and the provider
    /// address is what separates them.
    ///
    /// The service names a provider only once it serves the customer, so
    /// "has an address" IS "finished registering". That is what lets the
    /// share flow tell "confirm your email" from "register from
    /// scratch" without asking the service.
    #[dialog_common::test]
    async fn it_reads_how_far_registration_got() {
        use crate::router::customer::{Registration, registration};
        use tonk_account::customer::CustomerStatus;

        let (_app, state, _key) = fresh_repo("test-registration-states").await;
        let tonk = state.read().await;

        assert_eq!(
            registration(&tonk).await,
            Registration::Unregistered,
            "an account that never enrolled has registered nothing",
        );

        // Enrollment records the address but no provider: the service
        // withholds one until the emailed link is confirmed.
        crate::router::customer::record_customer_status(
            &tonk,
            CustomerStatus::Registered,
            "customer@example.test",
            None,
        )
        .await
        .expect("the status records");
        assert_eq!(
            registration(&tonk).await,
            Registration::AwaitingActivation {
                email: "customer@example.test".to_owned(),
            },
            "an enrolled account with no provider is still awaiting its email",
        );
        assert!(
            !crate::router::customer::is_active(&tonk).await,
            "awaiting activation is not served, so nothing may attach a remote",
        );

        // Activation is where the provider lands.
        crate::router::customer::record_customer_status(
            &tonk,
            CustomerStatus::Active,
            "customer@example.test",
            Some("https://hub.test/ucan/"),
        )
        .await
        .expect("the status records");
        assert_eq!(
            registration(&tonk).await,
            Registration::Served {
                provider: "https://hub.test/ucan/".to_owned(),
            },
            "an activated account names the provider its spaces attach to",
        );
        assert!(crate::router::customer::is_active(&tonk).await);

        // Suspension is terminal, and outranks a recorded provider: no
        // email confirms it away.
        crate::router::customer::record_customer_status(
            &tonk,
            CustomerStatus::Suspended,
            "customer@example.test",
            Some("https://hub.test/ucan/"),
        )
        .await
        .expect("the status records");
        assert_eq!(
            registration(&tonk).await,
            Registration::Suspended,
            "a suspended account is refused regardless of its recorded provider",
        );
        assert!(!crate::router::customer::is_active(&tonk).await);
    }

    /// Enable-sync still attaches when provisioning cannot run.
    ///
    /// A remote is not necessarily our access service, and the service
    /// may simply be unreachable. Refusing the attach on a failed
    /// provision would make a self-hosted endpoint unattachable, so the
    /// attach proceeds regardless — the gate is on the CREATE default,
    /// not on an explicit request to sync.
    #[dialog_common::test]
    async fn it_attaches_sync_even_when_provisioning_cannot_run() {
        let (app, state, _lsp) = api_router_with_state(test_state().await);
        let (key, subject) = put_repo_info(&app, "test-attach-without-provision").await;

        dispatch_enable_sync(&state, &subject, "https://example.test/ucan/", false, 1.0).await;

        assert!(
            has_remote_upstream(&state, &key).await,
            "an explicit enable-sync attaches even with no reachable service to provision against",
        );
    }

    /// Without the `share` marker the handler attaches and stops.
    #[dialog_common::test]
    async fn it_mints_only_when_asked_to_share() {
        let (app, state, _lsp) = api_router_with_state(test_state().await);
        let (key, subject) = put_repo_info(&app, "test-enable-sync-no-share").await;

        dispatch_enable_sync(&state, &subject, "https://example.test/ucan/", false, 1.0).await;

        // Assert the handler RAN before asserting what it declined to do.
        // Without this, deleting the handler outright would leave the
        // transient matching nothing, and the emptiness check below would
        // still pass -- proving only that no invitation appeared from thin
        // air.
        assert!(
            has_remote_upstream(&state, &key).await,
            "the handler ran and attached the remote"
        );
        assert!(
            content_invitations(&state, &key).await.is_empty(),
            "attach-only records no invitation"
        );
    }

    /// With the marker, the attach is followed by a mint — the single-click path.
    #[dialog_common::test]
    async fn it_mints_after_attaching_when_asked_to_share() {
        let (app, state, _lsp) = api_router_with_state(test_state().await);
        let (key, subject) = put_repo_info(&app, "test-enable-sync-share").await;

        dispatch_enable_sync(&state, &subject, "https://example.test/ucan/", true, 1.0).await;

        assert_eq!(
            content_invitations(&state, &key).await.len(),
            1,
            "the attach is followed by exactly one mint"
        );
    }

    /// Build the `:tonk/enable-sync` transient the FAB dispatches and run it
    /// through `dispatch`, the way `/transact` does after a commit. Going through
    /// `dispatch` (not the handler directly) means this also covers registration
    /// and trigger matching.
    async fn dispatch_enable_sync(
        state: &AppState,
        subject: &str,
        remote: &str,
        share: bool,
        time: f64,
    ) {
        let changes = sends(
            ":tonk/enable-sync",
            serde_json::json!({
                "space": subject,
                "remote": remote,
                "share": share.then_some(true),
                "time": time,
            }),
        );
        crate::router::command::invoke_commands(
            state,
            crate::router::CommandOrigin::default(),
            changes,
        )
        .await;
    }

    /// Whether the repo's `main` tracks a remote upstream — the exact condition
    /// `resolve_remote_url_with` probes.
    async fn has_remote_upstream(state: &AppState, repo: &str) -> bool {
        use dialog_repository::{RepositoryExt as _, Upstream};

        let tonk = state.read().await;
        let Ok(repository) = tonk
            .profile
            .space(repo)
            .load()
            .perform(&tonk.operator)
            .await
        else {
            return false;
        };
        let Ok(main) = repository
            .branch("main")
            .open()
            .perform(&tonk.operator)
            .await
        else {
            return false;
        };
        matches!(
            tonk_account::peer::upstream(&main),
            Some(Upstream::Remote { .. })
        )
    }

    /// `RemoveSpace` is refused unless it fired on the profile branch
    /// (empty origin repo) — the gate closing the finding that a
    /// same-shaped `dom.event.current-target.dataset/remove` fact
    /// committed on ANY content branch (a joined space's own notation, or
    /// a same-origin POST to that repo's `/transact`) could otherwise name
    /// and delete any space by DID. Fired here with a non-empty origin, as
    /// that cross-branch dispatch would produce; the replica record must
    /// survive untouched.
    #[dialog_common::test]
    async fn it_ignores_remove_space_from_a_non_profile_origin() {
        use tonk_schema::prelude::DidExt as _;

        let (_app, state, key) = fresh_repo("test-remove-non-profile-origin").await;

        let subject: dialog_varsig::Did = {
            let tonk = state.read().await;
            use dialog_repository::RepositoryExt as _;
            let repository: dialog_repository::Repository = tonk
                .profile
                .space(&key)
                .load()
                .perform(&tonk.operator)
                .await
                .expect("repo loads");
            repository.did()
        };

        let changes = sends(
            ":space/remove",
            serde_json::json!({ "subject": subject.as_str() }),
        );
        crate::router::command::invoke_commands(
            &state,
            crate::router::CommandOrigin {
                repo: "somerepo".to_string(),
                branch: "main".to_string(),
                client: None,
            },
            changes,
        )
        .await;

        let remaining = profile_replicas(&state).await;
        assert!(
            remaining.iter().any(|r| r.subject.0 == subject.this()),
            "a RemoveSpace fired from a non-profile origin must not remove the replica",
        );
    }

    /// The invite URL puts the seed in the fragment and the delegation in
    /// the query, on the resolved base — the host serving the space.
    ///
    /// Driven through [`long_invite_url`] directly rather than through the
    /// mint, which exercises the base resolution separately (the native
    /// chain test pins the link's origin to the space's remote).
    ///
    /// The fragment split is the load-bearing part. The seed must never
    /// reach a server, and shortening PUTs only the path + query — so a
    /// seed that slipped into the query would be uploaded to the shortcut
    /// service in plaintext.
    #[dialog_common::test]
    async fn it_builds_the_invite_url_on_the_resolved_base() {
        let url = super::long_invite_url(
            "https://tonk.example/join",
            "PROOF",
            "&remote=https%3A%2F%2Fhub%2Fucan%2F",
            "SEED",
            "did:key:zSpace",
        );

        let parsed = url::Url::parse(&url).expect("invite URL parses");
        assert_eq!(
            parsed.origin().ascii_serialization(),
            "https://tonk.example"
        );
        assert_eq!(parsed.path(), "/join");
        assert_eq!(parsed.fragment(), Some("SEED"));
        assert!(
            parsed
                .query_pairs()
                .any(|(key, value)| { key == "access" && value == "PROOF" })
        );
        assert!(
            parsed
                .query_pairs()
                .any(|(key, value)| { key == "remote" && value == "https://hub/ucan/" })
        );
        assert!(parsed.query_pairs().any(|(key, value)| {
            key == tonk_analytics::launch::CHANNEL_PARAMETER && value == "reshare"
        }));
        assert!(parsed.query_pairs().any(|(key, value)| {
            key == tonk_analytics::launch::SPACE_PARAMETER
                && value == tonk_analytics::anonymize("did:key:zSpace")
        }));

        // The secret is the fragment, never the query — everything before
        // `#` is what a shortcut PUT would upload.
        let (sent, fragment) = url.split_once('#').expect("the seed must be a fragment");
        assert_eq!(fragment, "SEED");
        assert!(
            !sent.contains("SEED"),
            "the seed must not appear in the path or query: {sent}",
        );
    }

    /// A modern delegation carries its endpoint in signed meta, so the
    /// `remote` suffix is empty — and empty must append *nothing*:
    /// `Invite::parse_url` rejects an empty `remote=`. (A repo with no
    /// endpoint at all never reaches the URL builder — the share
    /// pipeline refuses it first.)
    #[dialog_common::test]
    async fn it_omits_the_remote_when_the_chain_carries_the_endpoint() {
        let url = super::long_invite_url(
            "https://tonk.example/join",
            "PROOF",
            "",
            "SEED",
            "did:key:zSpace",
        );
        assert!(url.starts_with("https://tonk.example/join?access=PROOF&"));
        assert!(url.ends_with("#SEED"));
        assert!(url.contains("tonk_channel=reshare"));
        assert!(url.contains("tonk_space="));
        assert!(!url.contains("remote="));
        assert!(
            !url.contains("name="),
            "the name rides in the chain meta, never as a loose parameter: {url}"
        );
    }

    /// The ticket link is the space's address on the host serving it,
    /// with the membership key's seed in the fragment.
    ///
    /// The fragment split is the load-bearing part. The seed must never
    /// reach a server, and shortening PUTs only the path + query — so a
    /// seed that slipped into the query would be uploaded to the shortcut
    /// service in plaintext.
    #[dialog_common::test]
    async fn it_builds_the_ticket_link_on_the_serving_host() {
        let subject: dialog_varsig::Did =
            "did:key:z6MkhaXgBZDvotDkL5257faiztiGiC2QtKLGpbnnEGta2doK"
                .parse()
                .unwrap();
        let seed = [6u8; 32];
        let encoded = bs58::encode(seed).into_string();
        let link = tonk_invite::Ticket::new(
            subject.clone(),
            seed,
            &url::Url::parse("https://tonk.example/ucan/").unwrap(),
        )
        .and_then(|ticket| ticket.to_url())
        .expect("the link assembles");
        let url = super::with_referral(link, subject.as_str());

        let parsed = url::Url::parse(&url).expect("ticket link parses");
        assert_eq!(
            parsed.origin().ascii_serialization(),
            "https://tonk.example"
        );
        assert_eq!(parsed.path(), format!("/space/{subject}"));
        assert_eq!(parsed.fragment(), Some(encoded.as_str()));
        assert!(parsed.query_pairs().any(|(key, value)| {
            key == tonk_analytics::launch::CHANNEL_PARAMETER && value == "reshare"
        }));
        assert!(parsed.query_pairs().any(|(key, value)| {
            key == tonk_analytics::launch::SPACE_PARAMETER
                && value == tonk_analytics::anonymize(subject.as_str())
        }));
        assert!(
            !parsed.query_pairs().any(|(key, _)| key == "access"),
            "the grant waits in the space, never in the link: {url}"
        );

        // The secret is the fragment, never the query — everything before
        // `#` is what a shortcut PUT would upload.
        let (sent, fragment) = url.split_once('#').expect("the seed must be a fragment");
        assert_eq!(fragment, encoded);
        assert!(
            !sent.contains(&encoded),
            "the seed must not appear in the path or query: {sent}",
        );

        let ticket = tonk_invite::Ticket::parse_url(&url)
            .unwrap()
            .expect("the link reads back as a ticket");
        assert_eq!(ticket.subject(), &subject);
        assert_eq!(ticket.remote().as_str(), "https://tonk.example/ucan/");
    }
}

#[cfg(all(test, feature = "connection-invites", not(target_arch = "wasm32")))]
mod connection_invite_overlay_tests {
    use super::*;

    async fn space_did(state: &AppState, repo: &str) -> Did {
        let tonk = state.read().await;
        tonk.profile
            .space(repo)
            .load()
            .perform(&tonk.operator)
            .await
            .unwrap()
            .did()
    }

    async fn response_count(state: &AppState, repo: &str) -> usize {
        let tonk = state.read().await;
        let branch = tonk
            .reactor
            .repository(repo)
            .branch(CONTENT_BRANCH)
            .acquire(&tonk.operator)
            .await
            .unwrap();
        branch
            .state
            .stack()
            .query()
            .select(Query::<tonk_schema::command::AgentHandoffState> {
                this: Term::var("this"),
                status: Term::var("status"),
                link: Term::var("link"),
                account: Term::var("account"),
            })
            .perform(&tonk.operator)
            .try_vec()
            .await
            .unwrap()
            .len()
    }

    async fn response(state: &AppState, repo: &str) -> tonk_schema::command::AgentHandoffState {
        let tonk = state.read().await;
        let branch = tonk
            .reactor
            .repository(repo)
            .branch(CONTENT_BRANCH)
            .acquire(&tonk.operator)
            .await
            .unwrap();
        let rows: Vec<tonk_schema::command::AgentHandoffState> = branch
            .state
            .stack()
            .query()
            .select(Query::<tonk_schema::command::AgentHandoffState> {
                this: Term::var("this"),
                status: Term::var("status"),
                link: Term::var("link"),
                account: Term::var("account"),
            })
            .perform(&tonk.operator)
            .try_vec()
            .await
            .unwrap();
        assert_eq!(rows.len(), 1);
        rows.into_iter().next().unwrap()
    }

    #[derive(dialog_query::Attribute, Clone)]
    #[domain("xyz.tonk.agent-handoff")]
    pub struct Mode(pub String);
    #[derive(dialog_query::Concept, Clone, Debug)]
    pub struct InviteMode {
        this: dialog_corpus::Entity,
        mode: Mode,
    }
    async fn response_mode(state: &AppState, repo: &str) -> String {
        let tonk = state.read().await;
        let branch = tonk
            .reactor
            .repository(repo)
            .branch(CONTENT_BRANCH)
            .acquire(&tonk.operator)
            .await
            .unwrap();
        let rows: Vec<InviteMode> = branch
            .handle()
            .query()
            .select(Query::<InviteMode> {
                this: Term::var("this"),
                mode: Term::var("mode"),
            })
            .perform(&tonk.operator)
            .try_vec()
            .await
            .unwrap();
        assert_eq!(rows.len(), 1);
        rows[0].mode.0.clone()
    }

    async fn fab_query(tonk: &TonkState, repo: &str, body: &str) -> serde_json::Value {
        let wire: crate::reactor::Query = serde_json::from_str(body).unwrap();
        let rows = tonk
            .reactor
            .repository(repo)
            .branch(CONTENT_BRANCH)
            .query(wire.into_concept_query().unwrap())
            .perform(&tonk.operator)
            .await
            .unwrap();
        serde_json::to_value(rows).unwrap()
    }

    #[dialog_common::test]
    async fn connection_feedback_receipt_is_overlay_only() {
        let state = crate::router::command::tests::native::test_state().await;
        let repo = create_space_inner(&state, "Receipt feedback", None)
            .await
            .unwrap();
        let subject = space_did(&state, &repo).await;
        let tonk = state.read().await;
        let branch = tonk
            .reactor
            .repository(&repo)
            .branch(CONTENT_BRANCH)
            .acquire(&tonk.operator)
            .await
            .unwrap();
        let before = branch.handle().revision().unwrap().tree;
        publish_connection_receipt(&tonk, &repo, &subject, "first")
            .await
            .unwrap();
        publish_connection_receipt(&tonk, &repo, &subject, "second")
            .await
            .unwrap();
        publish_connection_invite(
            &tonk,
            &repo,
            &subject,
            &tonk.profile.did(),
            "scoped",
            "ready".into(),
            "https://example.test/#test-link".into(),
        )
        .await
        .unwrap();
        let body = tonk_fab::logic::agent_handoff_query_body(subject.as_str()).unwrap();
        let rows = fab_query(&tonk, &repo, &body).await;
        assert_eq!(rows.as_array().unwrap().len(), 1);
        assert_eq!(
            rows[0]["fields"]["receipt"],
            "id:tonk:agent-connection:second"
        );
        assert_eq!(rows[0]["fields"]["status"], "ready");
        assert_eq!(
            branch.handle().revision().unwrap().tree,
            before,
            "notification metadata must not change replicated space content"
        );
        branch.state.clear_overlay();
        let rows = fab_query(&tonk, &repo, &body).await;
        assert!(
            rows.as_array().unwrap().is_empty(),
            "notification metadata must not survive the session"
        );

        // Exercise the FAB's actual receipt query against the same durable
        // acknowledgement the CLI writes, without depending on seeded views.
        let receipt_body = tonk_fab::logic::agent_receipts_query_body();
        assert!(
            fab_query(&tonk, &repo, &receipt_body)
                .await
                .as_array()
                .unwrap()
                .is_empty()
        );
        tonk.reactor
            .repository(&repo)
            .branch(CONTENT_BRANCH)
            .transaction()
            .assert(tonk_schema::agent_connection::AgentConnectionConfirmation {
                this: "id:tonk:agent-connection:second".parse().unwrap(),
                status: tonk_schema::agent_connection::Status("Agent connection confirmed".into()),
            })
            .commit()
            .perform(&tonk.operator)
            .await
            .unwrap();
        let rows = fab_query(&tonk, &repo, &receipt_body).await;
        assert_eq!(rows.as_array().unwrap().len(), 1);
        assert_eq!(rows[0]["this"], "id:tonk:agent-connection:second");
    }

    #[test]
    fn connection_invite_recovery_classifies_real_service_codes() {
        for (code, status, mode) in [
            ("CustomerInactive", 409, "activation"),
            ("UnknownCustomer", 404, "account"),
            ("CustomerSuspended", 409, "unavailable"),
            ("Forbidden", 403, "denied"),
            ("Internal", 503, "retry"),
        ] {
            let error = TonkWorkerError::Upstream {
                status,
                code: Some(code.into()),
                message: "technical diagnostic".into(),
            };
            let recovery = connection_invite_recovery(&error);
            assert_eq!(recovery.0, mode);
            assert!(!recovery.1.contains("technical"));
        }
        assert_eq!(
            connection_invite_recovery(&TonkWorkerError::RootRequired).0,
            "account"
        );
        assert_eq!(
            connection_remote_recovery(super::super::create_invite::RemoteRefusal::NotSynced).0,
            "sync"
        );
    }

    #[dialog_common::test]
    async fn app_owned_connection_targets_only_the_selected_space() {
        let state = crate::router::command::tests::native::test_state().await;
        let selected = create_space_inner(&state, "Selected tool space", None)
            .await
            .unwrap();
        let other = create_space_inner(&state, "Other tool space", None)
            .await
            .unwrap();
        let selected_did = space_did(&state, &selected).await;
        let other_did = space_did(&state, &other).await;

        let profile =
            crate::router::CommandEnv::new(state.clone(), crate::router::CommandOrigin::default());
        dialog_capability::Provider::<tonk_schema::command::NewAgentInvite>::execute(
            &profile,
            tonk_schema::command::NewAgentInvite {
                this: "cmd:1".parse().unwrap(),
                space: Some(selected_did.to_string().parse().unwrap()),
                time: 1.0,
            },
        )
        .await
        .expect("the profile may hand off for the space it names");
        assert_eq!(response_count(&state, &selected).await, 1);
        assert_eq!(response_count(&state, &other).await, 0);

        let selected_space = crate::router::CommandEnv::new(
            state.clone(),
            crate::router::CommandOrigin {
                repo: selected,
                branch: CONTENT_BRANCH.into(),
                client: None,
            },
        );
        let refused = dialog_capability::Provider::<tonk_schema::command::NewAgentInvite>::execute(
            &selected_space,
            tonk_schema::command::NewAgentInvite {
                this: "cmd:1".parse().unwrap(),
                space: Some(other_did.to_string().parse().unwrap()),
                time: 1.0,
            },
        )
        .await;
        assert!(
            matches!(&refused, Err(failure) if failure.0.contains("only connect tools to itself")),
            "a space may not hand off for another space: {refused:?}"
        );
        assert_eq!(response_count(&state, &other).await, 0);
    }

    #[dialog_common::test]
    async fn connection_invite_recovery_requires_account_activation_and_explicit_sync() {
        let state = crate::router::command::tests::native::test_state().await;
        let repo = create_space_inner(&state, "Retained anonymous space", None)
            .await
            .unwrap();
        let env = crate::router::CommandEnv::new(
            state.clone(),
            crate::router::CommandOrigin {
                repo: repo.clone(),
                branch: CONTENT_BRANCH.into(),
                client: None,
            },
        );
        run_connection_invite(&env, false).await.unwrap();
        let anonymous = response(&state, &repo).await;
        assert!(anonymous.status.0.contains("create an account"));
        assert!(anonymous.link.0.is_empty());
        assert_eq!(response_mode(&state, &repo).await, "account");
        let subject = {
            let tonk = state.read().await;
            let repository = tonk
                .profile
                .space(&repo)
                .load()
                .perform(&tonk.operator)
                .await
                .unwrap();
            let subject = repository.did();
            let root = Ed25519Signer::import(&[78; 32]).await.unwrap();
            let grant = tonk_identity::delegation::mint_device_delegation(
                root.clone(),
                &tonk.profile.did(),
            )
            .await
            .unwrap();
            super::super::identity::persist_root(
                &tonk,
                tonk_worker_api::SaveRootRequest {
                    credential_id: "recovery-test".into(),
                    delegation_hex: hex::encode(grant.to_bytes().unwrap()),
                    passkey: None,
                    encryption_key: None,
                },
            )
            .await
            .unwrap();
            tonk.reactor
                .profile_repository()
                .branch("main")
                .transaction()
                .assert(tonk_schema::AccountRegistered::new(
                    root.did().this(),
                    "recovery@example.test".into(),
                    "https://example.test/ucan/".into(),
                    1,
                ))
                .commit()
                .perform(&tonk.operator)
                .await
                .unwrap();
            subject
        };
        run_connection_invite(&env, false).await.unwrap();
        assert!(
            response(&state, &repo)
                .await
                .status
                .0
                .contains("verify your email")
        );
        assert_eq!(response_mode(&state, &repo).await, "activation");
        {
            let tonk = state.read().await;
            let root = super::super::identity::local_root(&tonk).await.unwrap();
            let provider =
                tonk_account::AccountProviderRecord::attach("https://example.test/ucan/", 1)
                    .unwrap();
            tonk.profile
                .secrets()
                .site(tonk_account::ACCOUNT_PROVIDER_CREDENTIAL_SITE)
                .save(provider.encode().unwrap())
                .perform(&tonk.profile)
                .await
                .unwrap();

            tonk.reactor
                .profile_repository()
                .branch("main")
                .transaction()
                .assert(tonk_schema::AccountActive::new(root.root_did.this(), 2))
                .commit()
                .perform(&tonk.operator)
                .await
                .unwrap();
        }
        run_connection_invite(&env, false).await.unwrap();
        assert!(
            response(&state, &repo)
                .await
                .status
                .0
                .contains("turn on sync")
        );
        assert_eq!(response_mode(&state, &repo).await, "sync");
        {
            let tonk = state.read().await;
            let repository = tonk
                .profile
                .space(&repo)
                .load()
                .perform(&tonk.operator)
                .await
                .unwrap();
            assert_eq!(repository.did(), subject);
            assert!(matches!(
                super::super::create_invite::resolve_remote_url(&tonk, &repository)
                    .await
                    .unwrap(),
                super::super::create_invite::RemoteRequirement::Refused(_)
            ));
        }
        run_connection_invite(&env, true).await.unwrap();
        let ready = response(&state, &repo).await;
        assert_eq!(ready.status.0, "ready");
        assert_eq!(response_mode(&state, &repo).await, "scoped");
        assert!(ready.link.0.contains("#tonk-agent-v2="));
        let tonk = state.read().await;
        assert_eq!(
            tonk.profile
                .space(&repo)
                .load()
                .perform(&tonk.operator)
                .await
                .unwrap()
                .did(),
            subject
        );
    }

    #[dialog_common::test]
    async fn connection_invite_overlay_reuses_ready_and_requires_explicit_new_after_loss() {
        let state = crate::router::command::tests::native::test_state().await;
        let repo = create_space_inner(&state, "Invitation cache", None)
            .await
            .unwrap();
        {
            let tonk = state.read().await;
            let root = Ed25519Signer::import(&[77; 32]).await.unwrap();
            let grant =
                tonk_identity::delegation::mint_device_delegation(root, &tonk.profile.did())
                    .await
                    .unwrap();
            super::super::identity::persist_root(
                &tonk,
                tonk_worker_api::SaveRootRequest {
                    credential_id: "cache-test".into(),
                    delegation_hex: hex::encode(grant.to_bytes().unwrap()),
                    passkey: None,
                    encryption_key: None,
                },
            )
            .await
            .unwrap();
        }
        {
            let tonk = state.read().await;
            let provider =
                tonk_account::AccountProviderRecord::attach("https://example.test/ucan/", 1)
                    .unwrap();
            tonk.profile
                .secrets()
                .site(tonk_account::ACCOUNT_PROVIDER_CREDENTIAL_SITE)
                .save(provider.encode().unwrap())
                .perform(&tonk.profile)
                .await
                .unwrap();
        }
        enable_sync_inner(&state, &repo, "https://example.test/ucan/")
            .await
            .unwrap();
        // Prime the same public digest the successful issuer records. This
        // fixture exercises retention, not the separately tested grant mint.
        let link = "https://example.test/join#tonk-agent-v1=transient-test-bearer";
        let (subject, account, before) = {
            let tonk = state.read().await;
            let repository = tonk
                .profile
                .space(&repo)
                .load()
                .perform(&tonk.operator)
                .await
                .unwrap();
            let subject = repository.did();
            let root = super::super::identity::local_root(&tonk).await.unwrap();
            publish_connection_invite(
                &tonk,
                &repo,
                &subject,
                &root.root_did,
                "scoped",
                "ready".into(),
                link.into(),
            )
            .await
            .unwrap();
            CONNECTION_ISSUANCE
                .lock()
                .await
                .push(ReadyConnectionInvite {
                    state: std::sync::Arc::downgrade(&state),
                    subject: subject.clone(),
                    issuer: *blake3::hash(&root.bytes).as_bytes(),
                    link: *blake3::hash(link.as_bytes()).as_bytes(),
                });
            let branch = tonk
                .reactor
                .repository(&repo)
                .branch(CONTENT_BRANCH)
                .acquire(&tonk.operator)
                .await
                .unwrap();
            (
                subject,
                root.root_did,
                branch.handle().revision().unwrap().tree,
            )
        };
        let env = crate::router::CommandEnv::new(
            state.clone(),
            crate::router::CommandOrigin {
                repo: repo.clone(),
                branch: CONTENT_BRANCH.into(),
                client: None,
            },
        );
        let (one, two) = tokio::join!(
            run_connection_invite(&env, false),
            run_connection_invite(&env, false)
        );
        one.unwrap();
        two.unwrap();
        assert_eq!(response(&state, &repo).await.link.0, link);
        {
            let tonk = state.read().await;
            tonk.reactor
                .repository(&repo)
                .branch(CONTENT_BRANCH)
                .acquire(&tonk.operator)
                .await
                .unwrap()
                .state
                .clear_overlay();
        }
        for _ in 0..2 {
            run_connection_invite(&env, false).await.unwrap();
            let unavailable = response(&state, &repo).await;
            assert!(unavailable.link.0.is_empty());
            assert_eq!(response_mode(&state, &repo).await, "new");
            assert!(unavailable.status.0.contains("no longer in this session"));
        }
        // Even a matching ready response cannot supply an unissued bearer.
        {
            let tonk = state.read().await;
            publish_connection_invite(
                &tonk,
                &repo,
                &subject,
                &account,
                "scoped",
                "ready".into(),
                "https://example.test/join#tonk-agent-v1=unissued".into(),
            )
            .await
            .unwrap();
        }
        run_connection_invite(&env, false).await.unwrap();
        assert!(response(&state, &repo).await.link.0.is_empty());
        let tonk = state.read().await;
        let branch = tonk
            .reactor
            .repository(&repo)
            .branch(CONTENT_BRANCH)
            .acquire(&tonk.operator)
            .await
            .unwrap();
        assert_eq!(
            branch.handle().revision().unwrap().tree,
            before,
            "retaining or losing a transient invitation never writes durable space data"
        );
        assert_eq!(
            CONNECTION_ISSUANCE
                .lock()
                .await
                .iter()
                .filter(|entry| entry
                    .state
                    .upgrade()
                    .is_some_and(|candidate| std::sync::Arc::ptr_eq(&candidate, &state)))
                .count(),
            1
        );
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod meta_migration_tests {
    use super::*;

    /// A space an earlier release wrote has its meta branch laid out the
    /// earlier way too. The writes into it from this module (an upstream
    /// recorded on `PUT /api/repository/{key}`, a join renewed) go through
    /// dialog's `Branch` directly, not the reactor, so they move the branch
    /// to this release's format first; a commit into the earlier layout is
    /// refused.
    ///
    /// The refusal itself is pinned on both targets by
    /// dialog-repository's `a_branch_an_earlier_release_wrote_is_migrated_once`.
    #[dialog_common::test]
    async fn a_meta_branch_an_earlier_release_wrote_is_migrated_before_it_is_written() {
        let _trial = dialog_reactor::trial::helpers::as_of(dialog_reactor::trial::Build::Trial);
        use dialog_credentials::ed25519::Ed25519Signer;
        use dialog_varsig::Principal as _;

        let state = crate::router::command::tests::native::test_state().await;
        let tonk = state.read().await;
        let subject = Ed25519Signer::generate().await.unwrap().did();
        let key = subject.repo_key().to_owned();
        let repository = super::super::join::mount_replica_with_configuration(
            &tonk,
            &subject,
            RepositoryConfiguration::default(),
        )
        .await
        .expect("the replica mounts");

        let meta = tonk.reactor.repository(&key).branch(META_BRANCH);
        let handle = meta
            .acquire(&tonk.operator)
            .await
            .expect("the meta branch opens")
            .handle()
            .clone();
        // The reactor opened this branch while the mount was recording
        // into it directly; read the head the mount left.
        handle
            .refresh(&tonk.operator)
            .await
            .expect("the meta branch head is read");
        handle
            .rekey_storage(0)
            .perform(&tonk.operator)
            .await
            .expect("the meta branch is laid out the earlier way");
        assert!(
            meta.migration_pending(&tonk.operator)
                .await
                .expect("the layout is read"),
            "a meta branch the earlier release laid out needs migrating"
        );

        let configuration = RepositoryConfiguration::default().remote(
            "origin",
            RemoteConfiguration::new(dialog_repository::SiteAddress::from(
                dialog_remote_ucan::UcanAddress::new("https://sync.example.test/ucan/"),
            )),
        );
        // Not before a person asked for it.
        ensure_remote_config(&tonk, &repository, &key, &configuration)
            .await
            .expect_err("nothing is written into what the earlier release laid out");
        assert!(
            meta.migration_pending(&tonk.operator)
                .await
                .expect("the layout is read"),
            "and it is left as it was"
        );
        super::super::library::convert_space(&subject);
        ensure_remote_config(&tonk, &repository, &key, &configuration)
            .await
            .expect("the write moves the meta branch to this release's format first");
        // The write moved the branch through its own handle; the reactor's
        // cached handle learns the head on its next refresh.
        handle
            .refresh(&tonk.operator)
            .await
            .expect("the cached handle reads the moved head");
        assert!(
            !meta
                .migration_pending(&tonk.operator)
                .await
                .expect("the layout is read"),
            "the meta branch is in this release's format"
        );
    }
}
