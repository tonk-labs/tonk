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

use super::AppState;

mod duplication;
mod identity;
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

/// The attribute carrying the optional sync URL on a `space/create` or
/// `space/enable-sync` transient. Kept in step with those notation
/// commands' `remote` field `the:`.
const REMOTE_ATTR: &str = "xyz.tonk.command.create-space/remote";

/// The same field before the command took its own namespace: the DOM
/// read path that filled it. Still asserted by any branch seeded before
/// the migration, so both are read.
const LEGACY_REMOTE_ATTR: &str = "dom.event.current-target.elements.remote/value";

/// Optional short description carried by the new Hub create form. Kept out of
/// the typed command shape so older profile libraries that declare only the
/// required name continue to trigger the same provider.
const DESCRIPTION_ATTR: &str = "xyz.tonk.command.create-space/description";

/// The `space/create` transient's optional seed: the URL of a notation
/// document evaluated into the new space on top of the standard library
/// (see [`super::seed`]). Read from the raw facts for the same reasons as
/// the remote: the command is matched name-only, and a URL decodes as an
/// entity rather than as text.
const SEED_ATTR: &str = "xyz.tonk.command.create-space/seed";

const COPY_FROM_ATTR: &str = "xyz.tonk.command.create-space/copy-from";

/// Read the optional remote URL from a transient's facts, tolerating
/// both `Value::String` and `Value::Entity`.
///
/// A URL like `http://host/ucan/` round-trips through JSON, and the
/// worker's untagged `Value` deserialization picks `Entity` for any
/// string containing a `:` — so a `String`-typed concept field never
/// decodes a URL (that's the bug a `remote: String` field hit). Reading
/// the artifact directly sidesteps the concept decode and accepts either
/// representation. Empty/whitespace → `None` (a local-only space).
///
/// This is why `remote` is still not a field on [`CreateSpace`] even
/// after the command took its own namespace: the obstacle is how a URL
/// is *represented*, not how the command is *shaped*, and the two are
/// separate problems.
///
/// [`CreateSpace`]: tonk_schema::command::CreateSpace
fn remote_from_facts(facts: &[dialog_corpus::Fact]) -> Option<String> {
    use dialog_corpus::Value;

    facts
        .iter()
        .find(|artifact| {
            let the = artifact.the.to_string();
            the == REMOTE_ATTR || the == LEGACY_REMOTE_ATTR
        })
        .and_then(|artifact| match &artifact.is {
            Value::String(url) => Some(url.clone()),
            Value::Entity(uri) => Some(uri.to_string()),
            _ => None,
        })
        .map(|url| url.trim().to_string())
        .filter(|url| !url.is_empty())
}

fn description_from_facts(facts: &[dialog_corpus::Fact]) -> Option<String> {
    use dialog_corpus::Value;

    facts
        .iter()
        .find(|artifact| artifact.the.to_string() == DESCRIPTION_ATTR)
        .and_then(|artifact| match &artifact.is {
            Value::String(value) => Some(value.trim().to_owned()),
            Value::Entity(value) => Some(value.to_string().trim().to_owned()),
            _ => None,
        })
        .filter(|value| !value.is_empty())
}

fn seed_from_facts(facts: &[dialog_corpus::Fact]) -> Option<String> {
    use dialog_corpus::Value;

    facts
        .iter()
        .find(|artifact| artifact.the.to_string() == SEED_ATTR)
        .and_then(|artifact| match &artifact.is {
            Value::String(value) => Some(value.trim().to_owned()),
            Value::Entity(value) => Some(value.to_string().trim().to_owned()),
            _ => None,
        })
        .filter(|value| !value.is_empty())
}

/// The `space/create` transient's optional `open` flag.
///
/// Absent (or false) means create only — the space appears in the Hub and
/// the person stays where they are. Present and true means create and
/// navigate, which is what the Hub's own create form asks for.
///
/// Read from the raw facts rather than declared on [`CreateSpace`] for
/// the same reason the remote is: the command is matched name-only, so a
/// declared field would make every create that omits it fail to decode.
const OPEN_ATTR: &str = "xyz.tonk.command.create-space/open";

/// Whether the create asked, explicitly, to stay where it is: an `open`
/// field that says no. A create that carries no `open` field still lands
/// its creator in the new space, as every create did before the hub's
/// inline row asked to stay.
fn stays_from_facts(facts: &[dialog_corpus::Fact]) -> bool {
    use dialog_corpus::Value;

    facts
        .iter()
        .find(|artifact| artifact.the.to_string() == OPEN_ATTR)
        .is_some_and(|artifact| match &artifact.is {
            Value::Boolean(open) => !*open,
            Value::String(text) => matches!(text.trim(), "false" | "0"),
            Value::Entity(uri) => uri.to_string() == "case:false",
            _ => false,
        })
}

/// Whether the create should navigate the caller into the new space.
#[cfg(test)]
fn open_from_facts(facts: &[dialog_corpus::Fact]) -> bool {
    use dialog_corpus::Value;

    facts
        .iter()
        .find(|artifact| artifact.the.to_string() == OPEN_ATTR)
        .map(|artifact| match &artifact.is {
            Value::Boolean(open) => *open,
            // A form field arrives as text; treat anything but an
            // explicit falsehood as asking to open, since carrying the
            // field at all is the request.
            Value::String(text) => !matches!(text.trim(), "" | "false" | "0"),
            Value::Entity(uri) => uri.to_string() != "case:false",
            _ => false,
        })
        .unwrap_or(false)
}

/// The `tonk:enable-sync` transient's target space, read from the raw facts.
const ENABLE_SYNC_SPACE_ATTR: &str = "xyz.tonk.enable-sync/space";

/// The `tonk:enable-sync` transient's endpoint, read from the raw facts.
const ENABLE_SYNC_REMOTE_ATTR: &str = "xyz.tonk.enable-sync/remote";

/// Marker asking the handler to mint once the remote is attached.
const ENABLE_SYNC_SHARE_ATTR: &str = "xyz.tonk.enable-sync/share";

/// Read a fact's value as a string, tolerating both the `String` and
/// `Entity` representations — a URL or a DID round-trips through JSON as an
/// `Entity` (any `:`-bearing string does), so a single-representation read
/// would silently miss them. Mirrors [`remote_from_facts`].
fn text_fact(facts: &[dialog_corpus::Fact], attribute: &str) -> Option<String> {
    text_fact_any_target(facts, attribute)
}

fn text_fact_any_target(facts: &[dialog_corpus::Fact], attribute: &str) -> Option<String> {
    use dialog_corpus::Value;

    facts
        .iter()
        .find(|artifact| artifact.the.to_string() == attribute)
        .and_then(|artifact| match &artifact.is {
            Value::String(text) => Some(text.clone()),
            Value::Entity(entity) => Some(entity.to_string()),
            _ => None,
        })
        .map(|text| text.trim().to_string())
        .filter(|text| !text.is_empty())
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

/// The full decode surface of a `space/create` (or legacy topbar
/// `space/enable-sync`) transient: the typed [`CreateSpace`] command —
/// current or legacy shape — plus the optional sync URL read straight
/// from the raw facts by [`remote_from_facts`].
///
/// `CreateSpace` is matched **name-only** so it keeps decoding against an
/// older, frozen profile descriptor (see [`CreateSpace`]). The remote is
/// NOT a concept field, both because a required field would break the
/// frozen-descriptor match and because a URL deserializes as
/// `Value::Entity`, which a `String` field can't decode — this wrapper's
/// hand-written [`Decode`](crate::reactor::Decode) is what lets the
/// typed provider still see it.
///
/// [`CreateSpace`]: tonk_schema::command::CreateSpace
pub(crate) struct CreateSpaceRequest {
    /// The decoded command (a legacy shape arrives converted).
    command: tonk_schema::command::CreateSpace,
    /// The optional sync URL, read from the raw facts.
    remote: Option<String>,
    /// The optional description, read from the transient's raw facts.
    description: Option<String>,
    /// The optional seed URL, read from the transient's raw facts.
    seed: Option<String>,
    template: Option<String>,
    /// Source space whose main-branch content should be copied.
    copy_from: Option<String>,
    /// The create asked to stay where it is rather than open the space.
    stay: bool,
}

impl crate::reactor::Decode for CreateSpaceRequest {
    fn concepts() -> Vec<&'static dialog_query::ConceptDescriptor> {
        crate::reactor::Migrated::<
            tonk_schema::command::CreateSpace,
            tonk_schema::command::legacy::CreateSpace,
        >::concepts()
    }

    fn decode(_this: dialog_corpus::Entity, facts: &[dialog_corpus::Fact]) -> Option<Self> {
        let command = crate::reactor::Migrated::<
            tonk_schema::command::CreateSpace,
            tonk_schema::command::legacy::CreateSpace,
        >::new()
        .decode(facts)?;
        Some(Self {
            command,
            remote: remote_from_facts(facts),
            description: description_from_facts(facts),
            seed: seed_from_facts(facts),
            template: facts
                .iter()
                .find(|fact| fact.the.as_str() == "xyz.tonk.command.create-space/template")
                .and_then(|fact| match &fact.is {
                    dialog_corpus::Value::String(value) => Some(value.clone()),
                    dialog_corpus::Value::Entity(value) => Some(value.to_string()),
                    _ => None,
                }),
            copy_from: facts
                .iter()
                .find(|fact| fact.the.as_str() == COPY_FROM_ATTR)
                .map(|fact| match &fact.is {
                    dialog_corpus::Value::String(value) => value.clone(),
                    dialog_corpus::Value::Entity(value) => value.to_string(),
                    _ => String::new(),
                }),
            stay: stays_from_facts(facts),
        })
    }
}

impl dialog_capability::Command for CreateSpaceRequest {
    type Input = Self;
    type Output = tonk_schema::invocation::Outcome;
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
impl dialog_capability::Provider<CreateSpaceRequest> for crate::router::CommandEnv {
    async fn execute(&self, request: CreateSpaceRequest) -> Outcome {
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
    request: CreateSpaceRequest,
) -> Outcome {
    let receipt = request.command.this.clone();
    let name = request.command.name.0;
    let remote = request.remote;
    let description = request.description;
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
        request.seed
    );

    // A seed is fetched and checked before anything is created, so one that
    // cannot be used fails the create instead of leaving a space without the
    // definitions it was made for.
    if request.template.is_some() && (request.seed.is_some() || request.copy_from.is_some()) {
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
    let seed = match request.template.as_ref().or(request.seed.as_ref()) {
        None => None,
        Some(reference) => match prepare_seed(reference, request.template.is_some()).await {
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
    let copy = match &request.copy_from {
        Some(source) => {
            let result = if request.seed.is_some() {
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
    if let Some(seed) = seed {
        let applied = {
            let tonk = env.state().read().await;
            super::evaluate::seed_syntax_on_branch(
                &tonk,
                tonk.reactor.repository(&key).branch("main"),
                seed,
            )
            .await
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
    if !request.stay {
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
    //    (`remote_from_facts` already dropped empty/blank URLs.)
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
async fn prepare_seed(reference: &str, template: bool) -> Result<tonk_notation::Syntax, String> {
    // GAP: a custom seed is checked against the YAML core, whatever main
    // seed a new space is given (`standard_library_url`). Once core ships
    // in the notation, a seed has to be checked against that core, which
    // needs a check that reads YAML against notation declarations.
    let library = fetch_standard_library(STANDARD_LIBRARY_URL)
        .await
        .map_err(|error| format!("the standard library is unavailable: {error}"))?;
    let core = super::library::parse(&library)
        .await
        .map_err(|error| format!("the standard library does not parse: {error}"))?;
    if template {
        super::seed::prepare_template(reference, &core).await
    } else {
        super::seed::prepare(reference, &core).await
    }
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

/// The FAB's routeless share claim's target-space attribute — the
/// `xyz.tonk.invite/space` fact asserted alongside the `tonk:invite`
/// transient. Kept in sync with
/// [`tonk_schema::domain::command::invite::Space`]'s derived attribute.
///
/// NOT a matched field on [`tonk_schema::command::Invite`]: every existing
/// space's `tonk:invite` descriptor is frozen without it, and a required
/// field would make those transients silently fail to match (the transient
/// commits, no handler runs) — see that type's doc and
/// `docs/evolving-command-concepts.md`, which records the same mistake with
/// `CreateSpace.remote`.
const INVITE_SPACE_ATTR: &str = "xyz.tonk.invite/space";

/// Read the target space DID from a `tonk:invite` transient's facts,
/// opportunistically — mirrors [`remote_from_facts`].
///
/// `Some` when the FAB's newer profile-dispatched share claim named its
/// target explicitly (asserted as either a `Value::Entity` DID or a
/// `Value::String`, tolerating both representations like `remote_from_facts`
/// does). `None` for an older claim carrying no such fact — the handler
/// falls back to the dispatch origin in that case.
fn invite_space_from_facts(facts: &[dialog_corpus::Fact]) -> Option<String> {
    use dialog_corpus::Value;

    facts
        .iter()
        .find(|artifact| artifact.the.to_string() == INVITE_SPACE_ATTR)
        .and_then(|artifact| match &artifact.is {
            Value::String(space) => Some(space.clone()),
            Value::Entity(entity) => Some(entity.to_string()),
            _ => None,
        })
        .map(|space| space.trim().to_string())
        .filter(|space| !space.is_empty())
}

/// The full decode surface of a `tonk:invite` transient: the typed
/// [`Invite`] command — current or legacy shape — plus the optional
/// target space read from the raw facts by [`invite_space_from_facts`]
/// (NOT a matched `Invite` field — every existing space's frozen
/// `tonk:invite` descriptor lacks it).
///
/// [`Invite`]: tonk_schema::command::Invite
pub(crate) struct InviteRequest {
    /// The decoded command (a legacy shape arrives converted).
    command: tonk_schema::command::Invite,
    /// The fact-named target space, when the FAB's routeless share
    /// claim named one.
    space: Option<String>,
}

impl crate::reactor::Decode for InviteRequest {
    fn concepts() -> Vec<&'static dialog_query::ConceptDescriptor> {
        crate::reactor::Migrated::<
            tonk_schema::command::Invite,
            tonk_schema::command::legacy::Invite,
        >::concepts()
    }

    fn decode(_this: dialog_corpus::Entity, facts: &[dialog_corpus::Fact]) -> Option<Self> {
        let command = crate::reactor::Migrated::<
            tonk_schema::command::Invite,
            tonk_schema::command::legacy::Invite,
        >::new()
        .decode(facts)?;
        Some(Self {
            command,
            space: invite_space_from_facts(facts),
        })
    }
}

impl dialog_capability::Command for InviteRequest {
    type Input = Self;
    type Output = tonk_schema::invocation::Outcome;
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
/// `tonk:invitation` and assembles the final URL.
///
/// The target is the fact-named space when the FAB's routeless,
/// profile-dispatched share claim named one, else the dispatch origin
/// (the shape every existing space's frozen `tonk:invite` descriptor
/// still dispatches). A content branch naming a DIFFERENT space is
/// refused — see [`CommandEnv::may_target_space`](crate::router::CommandEnv::may_target_space).
///
/// [`Invite`]: tonk_schema::command::Invite
/// [`Authorization`]: tonk_schema::command::Authorization
/// [`Credential`]: tonk_schema::command::Credential
#[dialog_capability::provider]
impl dialog_capability::Provider<InviteRequest> for crate::router::CommandEnv {
    async fn execute(&self, request: InviteRequest) -> Outcome {
        execute_invite(self.clone(), request).await
    }
}

async fn execute_invite(env: crate::router::CommandEnv, request: InviteRequest) -> Outcome {
    use tonk_schema::prelude::DidExt as _;

    let repo_name = request
        .space
        .and_then(|space| space.parse::<dialog_varsig::Did>().ok())
        .map(|did| did.repo_key().to_owned())
        .unwrap_or_else(|| env.origin().repo.clone());
    // The triggering click's timestamp, echoed onto a refusal so a
    // later resubscribe can tell this refusal from a replay of an
    // older one — see `publish_share_blocked`.
    let time = request.command.time.0;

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

/// The full decode surface of a `tonk:enable-sync` transient: the typed
/// [`EnableSync`] command — current or legacy shape — plus its target
/// `space`, optional `remote` endpoint, and `share` marker, all read
/// from the raw facts (a DID or URL round-trips through JSON as a
/// `Value::Entity`, which a `String` concept field can't decode — see
/// [`text_fact`]).
///
/// [`EnableSync`]: tonk_schema::command::EnableSync
pub(crate) struct EnableSyncRequest {
    /// The decoded command (a legacy shape arrives converted).
    command: tonk_schema::command::EnableSync,
    /// The target space DID, read from the raw facts.
    space: Option<String>,
    /// The endpoint to attach; absent means "wherever this account
    /// syncs".
    remote: Option<String>,
    /// Whether to mint an invite once attached.
    share: bool,
}

impl crate::reactor::Decode for EnableSyncRequest {
    fn concepts() -> Vec<&'static dialog_query::ConceptDescriptor> {
        crate::reactor::Migrated::<
            tonk_schema::command::EnableSync,
            tonk_schema::command::legacy::EnableSync,
        >::concepts()
    }

    fn decode(_this: dialog_corpus::Entity, facts: &[dialog_corpus::Fact]) -> Option<Self> {
        let command = crate::reactor::Migrated::<
            tonk_schema::command::EnableSync,
            tonk_schema::command::legacy::EnableSync,
        >::new()
        .decode(facts)?;
        Some(Self {
            command,
            space: text_fact(facts, ENABLE_SYNC_SPACE_ATTR),
            remote: text_fact(facts, ENABLE_SYNC_REMOTE_ATTR),
            share: text_fact(facts, ENABLE_SYNC_SHARE_ATTR).is_some(),
        })
    }
}

/// The existing handoff trigger plus an explicit request for a new bearer.
/// Mount events omit `fresh`, so ordinary reconciliation reuses the session link.
pub(crate) struct AgentHandoffRequest {
    fresh: bool,
    /// Explicit target for routeless app chrome. Frozen space views omit it
    /// and continue to use their dispatch origin.
    space: Option<String>,
}

const AGENT_HANDOFF_SPACE_ATTR: &str = "xyz.tonk.agent-handoff/space";

impl crate::reactor::Decode for AgentHandoffRequest {
    fn concepts() -> Vec<&'static dialog_query::ConceptDescriptor> {
        <tonk_schema::command::AgentHandoff as crate::reactor::Decode>::concepts()
    }

    fn decode(this: dialog_corpus::Entity, facts: &[dialog_corpus::Fact]) -> Option<Self> {
        <tonk_schema::command::AgentHandoff as crate::reactor::Decode>::decode(this, facts)?;
        Some(Self {
            fresh: text_fact(facts, "xyz.tonk.agent-handoff/fresh").as_deref() == Some("new"),
            space: text_fact(facts, AGENT_HANDOFF_SPACE_ATTR),
        })
    }
}

impl dialog_capability::Command for AgentHandoffRequest {
    type Input = Self;
    type Output = tonk_schema::invocation::Outcome;
}

/// Mint an account-scoped handoff for the originating space.
#[dialog_capability::provider]
impl dialog_capability::Provider<AgentHandoffRequest> for crate::router::CommandEnv {
    async fn execute(&self, request: AgentHandoffRequest) -> Outcome {
        let repo = request
            .space
            .and_then(|space| space.parse::<dialog_varsig::Did>().ok())
            .map(|did| did.repo_key().to_owned())
            .unwrap_or_else(|| self.origin().repo.clone());
        if repo.is_empty() || !self.may_target_space(&repo) {
            log!(
                "agent handoff ignored: origin '{}' may not target '{}'",
                self.origin().repo,
                repo
            );
            return Err(Failure::new(
                "a space can only connect tools to itself, not to another space",
            ));
        }
        if let Err(error) = run_agent_handoff(self, request.fresh, &repo).await {
            log!("agent handoff failed: {error}");
            return Err(Failure::new(format!(
                "couldn't make a tool connection invite: {error}"
            )));
        }
        // A handoff that could not be made still finishes `Ok`, having
        // published why in its state row, so the outcome is read from there.
        agent_handoff_outcome(self, &repo).await
    }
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
        .handle()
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
                .handle()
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
            .handle()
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
        let outcome = dialog_capability::Provider::<AgentHandoffRequest>::execute(
            &env,
            AgentHandoffRequest {
                fresh: true,
                space: None,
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
        let outcome = dialog_capability::Provider::<AgentHandoffRequest>::execute(
            &env,
            AgentHandoffRequest {
                fresh: true,
                space: Some(target.clone()),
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
                .handle()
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

impl dialog_capability::Command for EnableSyncRequest {
    type Input = Self;
    type Output = tonk_schema::invocation::Outcome;
}

/// Run the `tonk:enable-sync` command: attach a sync remote to an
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
impl dialog_capability::Provider<EnableSyncRequest> for crate::router::CommandEnv {
    async fn execute(&self, request: EnableSyncRequest) -> Outcome {
        execute_enable_sync(self.clone(), request).await
    }
}

async fn execute_enable_sync(
    env: crate::router::CommandEnv,
    request: EnableSyncRequest,
) -> Outcome {
    use dialog_corpus::Entity;
    use tonk_schema::prelude::DidExt as _;

    let time = request.command.time.0;
    let share = request.share;
    let Some(space) = request.space else {
        log!("EnableSync: missing space, skipping");
        return Err(Failure::new("no space was named to sync"));
    };
    // An absent remote means "wherever this account syncs" — the
    // page no longer derives an endpoint from its own origin,
    // which it could not even do reliably: a sealed guest's
    // document is `about:srcdoc`, so it had to be told its own
    // origin by the portal bridge first, and a share before that
    // arrived did nothing at all.
    let remote = match request.remote {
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
/// `time` is the triggering `tonk:invite` transient's timestamp — unused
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
    // empty rather than removed: `tonk:authorization.remote` is a required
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
    // which would also drop the tab's `tonk:site` fact and collapse the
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
    // tab's `tonk:site`), so this is a guarantee, not a recovery: if no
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
            .0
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
        Done::with(command.space.0)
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
        let name = command.name.0;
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
/// The space-side `tonk/rename-repository` rule (`core.yaml`) binds the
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

        let Ok(did) = command.space.0.to_string().parse::<dialog_varsig::Did>() else {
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

        let result = run_rename_repository(self, &repo, &command.name.0).await;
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
        let subject = command.subject.0;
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
        if let Err(error) = remove_space_inner(self.state(), &subject).await {
            log!("RemoveSpace '{}' failed: {}", subject, error);
            report_space_removal(
                self.state(),
                &receipt,
                "failed",
                "Couldn't remove this space. Try again.",
            )
            .await;
            Err(Failure::new("Couldn't remove this space. Try again."))
        } else {
            report_space_removal(self.state(), &receipt, "removed", "").await;
            Done::with(subject.this())
        }
    }
}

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
pub(crate) async fn remove_space_inner(
    state: &AppState,
    subject: &Did,
) -> Result<(), RepositoryError> {
    // Syncs hold no guard over the state across their round trips, so the
    // write guards below no longer wait for one of this space to finish.
    // Its gate does: closing it waits out every pull, push and sync of the
    // space in flight, and keeps a new one from starting until the space
    // is gone. Only this space's syncs wait; nothing else does.
    let gate = state.read().await.sync_queue.gate(subject.repo_key());
    let _closed = gate.write().await;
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
    if other_profiles {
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
    Ok(())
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
    enable_sync_for_repository(&tonk, key, remote, true).await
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
async fn enable_sync_for_repository(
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
        let source = standard_library_url();
        let scaffold = fetch_standard_library(source)
            .await
            .map_err(|e| RepositoryError::Internal(format!("fetch '{source}': {e}")))?;

        // The name rides the record commit, not the install commit: an
        // upgrade reverts the install commit, and the name is the space's
        // own. Both are published together, so the space never shows
        // without its name.
        let name = repository_name_claims(subject, display_name, description)?;
        let tonk = state.read().await;
        for branch_name in branches {
            install_fresh_seed(&tonk, key, branch_name, &scaffold, &name)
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

/// URL of the served standard-library notation asset, copied into
/// the dist from `tonk-core/assets/library/core.yaml` by trunk. Seeded
/// onto each space's content branch. Only referenced from the
/// SW-scoped background seed path, so it is wasm-only: the native tests
/// that also read it went with the template libraries.
const STANDARD_LIBRARY_URL: &str = "/library/core.yaml";

/// The main seed a new space is seeded with: [`STANDARD_LIBRARY_URL`], or
/// the successor [`super::library::SUCCESSORS`] lists for it. What is
/// fetched and what the install records as its source are this one URL.
pub(super) fn standard_library_url() -> &'static str {
    super::library::Successors::SHIPPED.shipped(STANDARD_LIBRARY_URL)
}

/// The profile library the profile's meta branch runs:
/// [`PROFILE_LIBRARY_URL`], or the successor listed for it.
fn profile_library_url() -> &'static str {
    super::library::Successors::SHIPPED.shipped(PROFILE_LIBRARY_URL)
}

/// URL of the lean profile library — only the `space` concept and the
/// Hub directory view. Seeded onto the profile's meta branch, which
/// backs nothing but the Hub, so it doesn't pay to write the full
/// workspace/board/sheet library it never reads. Only referenced from
/// the SW-scoped profile seed path.
const PROFILE_LIBRARY_URL: &str = "/library/profile.yaml";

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

/// Complete desired profile-library input, derived from the shipped document
/// before it is evaluated against any populated branch.
#[derive(Clone)]
struct PreparedProfileLibrary {
    /// Where the document was fetched from, which the install records.
    url: String,
    source: String,
    target: String,
    assertions: Vec<super::claim::RawClaim>,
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

    async fn acquire(&self, tonk: &TonkState) -> Result<PreparedProfileLibrary, RepositoryError> {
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
        let url = profile_library_url();
        let library = fetch_profile_library(url)
            .await
            .map_err(|e| RepositoryError::Internal(format!("fetch profile library: {e}")))?;
        let prepared = prepare_profile_library_from(tonk, url, library).await?;
        *cached = Some(prepared.clone());
        Ok(prepared)
    }

    /// Make `library` the acquired input, as the shipped profile library
    /// (see [`profile_library_url`]): a development hot swap edits that
    /// file.
    async fn replace_input(
        &self,
        tonk: &TonkState,
        library: String,
    ) -> Result<PreparedProfileLibrary, RepositoryError> {
        let prepared = prepare_profile_library_from(tonk, profile_library_url(), library).await?;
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

/// The seed a space is running: both halves, joined on the seed entity.
///
/// `seed/available` carries identity and source; `seed/installed` adds
/// the version its install commit landed at. A space that has fetched an
/// update has the first without the second for THAT seed, which is why
/// the version is read separately rather than assumed present.
#[derive(Clone)]
struct InstalledSeed {
    /// The seed's entity — the hash of its bytes.
    seed: dialog_corpus::Entity,
    /// Where those bytes were fetched from.
    source: String,
    /// The version of the commit that installed it.
    version: String,
    /// Whether that commit holds the whole library: the install was recorded
    /// as [`tonk_schema::SeedInstall`], with no record a release from
    /// before wrote beside it.
    complete: bool,
}

/// One complete installation record for the exact profile-library source.
#[derive(Clone)]
struct ProfileInstallation {
    available: tonk_schema::SeedAvailable,
    installed: tonk_schema::SeedInstalled,
}

/// Which install a source's record belongs to: a library component's own
/// (its document, whichever notation it is written in), or the space's main
/// seed (`core.yaml`, `core.clj`, or a custom seed) for every other source.
/// A space runs one main seed and any number of components, each recorded,
/// upgraded and reverted on its own.
///
/// A component's YAML document and its port to the notation are one
/// lineage, so a space moving from one to the other reverts the install it
/// recorded and installs the successor, rather than running both.
fn lineage(source: &str) -> &str {
    if super::library::is_component_url(source) {
        super::library::document(source)
    } else {
        "main"
    }
}

/// Every install a space has recorded, each joined with its source.
async fn installed_seeds(
    tonk: &TonkState,
    session: &crate::reactor::BranchSession,
) -> Result<Vec<InstalledSeed>, String> {
    use dialog_query::{Output as _, Query, Term};

    let legacy: Vec<tonk_schema::SeedInstalled> = session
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
        .map_err(|e| format!("{e:?}"))?;
    let complete: Vec<tonk_schema::SeedInstall> = session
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
        .map_err(|e| format!("{e:?}"))?;
    let records = legacy
        .into_iter()
        .map(|record| (record.this, record.version.0, false))
        .chain(
            complete
                .into_iter()
                .map(|record| (record.this, record.version.0, true)),
        );

    let mut seeds = Vec::new();
    for (seed, version, complete) in records {
        let available: Vec<tonk_schema::SeedAvailable> = session
            .handle()
            .query()
            .select(Query::<tonk_schema::SeedAvailable> {
                this: Term::from(seed.clone()),
                source: Term::var("source"),
                replaces: Term::var("replaces"),
            })
            .perform(&tonk.operator)
            .try_vec()
            .await
            .map_err(|e| format!("{e:?}"))?;
        let Some(source) = available.into_iter().next() else {
            // The install half without its identity half. A seed is always
            // written as both, so this means the record was damaged.
            return Err(format!("seed {seed} records no source"));
        };
        seeds.push(InstalledSeed {
            seed,
            source: source.source.0,
            version,
            complete,
        });
    }
    Ok(seeds)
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
    let mut seeds: Vec<InstalledSeed> = installed_seeds(tonk, session)
        .await?
        .into_iter()
        .filter(|seed| lineage(&seed.source) == in_lineage)
        .collect();
    // Legacy records come first in `installed_seeds`; keep the first.
    Ok((!seeds.is_empty()).then(|| seeds.remove(0)))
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
    let ours: std::collections::HashSet<String> = installed_seeds(tonk, session)
        .await
        .map_err(|e| RepositoryError::Internal(format!("read seed record: {e}")))?
        .into_iter()
        .filter(|seed| lineage(&seed.source) == in_lineage)
        .map(|seed| seed.seed.to_string())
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
        if ours.contains(&record.this.to_string()) {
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
        if ours.contains(&record.this.to_string()) {
            record.retract(&mut changes);
        }
    }
    Ok(changes
        .into_instructions()
        .into_iter()
        .filter_map(|instruction| match instruction {
            dialog_corpus::Instruction::Retract(claim) => Some(super::claim::RawClaim {
                the: claim.the,
                of: claim.of,
                is: claim.is,
                policy: dialog_corpus::Cardinality::Many,
            }),
            _ => None,
        })
        .collect())
}

/// Check whether a newer seed is waiting for the space the command names.
///
/// Target-agnostic: the source fetch resolves through
/// `fetch_standard_library`, which already answers natively from the
/// embedded libraries, so a CLI or a test can check for an update too.
#[dialog_capability::provider]
impl dialog_capability::Provider<tonk_schema::command::CheckUpdate> for crate::router::CommandEnv {
    async fn execute(&self, command: tonk_schema::command::CheckUpdate) -> Outcome {
        let key = command.space.0.to_string();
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
        Done::with(command.space.0)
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
        let space = command.space.0.clone();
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
/// installed seed, `None` when the space is already current, and `Err`
/// with a message meant for the person when the check could not run.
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

    let source = super::library::Successors::SHIPPED.shipped(&current.source);
    let library = fetch_standard_library(source)
        .await
        .map_err(|e| format!("could not fetch {source}: {e}"))?;

    let seed = super::library::version_of(source, &library).await;
    if seed == current.seed.to_string() {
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
    upgrade_seed_with(tonk, key, super::library::Successors::SHIPPED).await
}

/// [`upgrade_seed`] with the successors `successors` lists: a seed or a
/// component recorded from a document that has one moves to it.
async fn upgrade_seed_with(
    tonk: &TonkState,
    key: &str,
    successors: super::library::Successors,
) -> Result<bool, RepositoryError> {
    let Some((key, session, current)) = installed_seed(tonk, key).await? else {
        return Ok(false);
    };
    // The install commits below write into the branch directly; a branch
    // an earlier release wrote is moved to this release's format first,
    // once per process, as every read and commit through the reactor does.
    if let Err(error) = tonk
        .reactor
        .repository(&key)
        .branch(CONTENT_BRANCH)
        .migrate_once(&tonk.operator)
        .await
    {
        log!("seed upgrade: migrating '{key}' failed: {error}");
    }

    // Re-fetch the space's OWN source, not the shipped one. A space on a
    // custom seed follows that seed; comparing against `core.yaml` would
    // force it onto the built-in library on its next mount. A source with
    // a successor (a YAML document ported to the notation) follows it.
    let source = successors.shipped(&current.source).to_owned();
    let library = fetch_library_document(&source)
        .await
        .map_err(|e| RepositoryError::Internal(format!("fetch '{source}': {e}")))?;
    let upgraded =
        install_seed_from(tonk, &key, &session, current, &source, library, successors).await?;
    Ok(upgrade_components_with(tonk, &key, &session, successors).await? | upgraded)
}

/// Bring every component space `key` installed up to its shipped version,
/// each from its own source, as [`upgrade_seed`] does after the seed.
/// Whether any of them changed.
#[cfg(test)]
async fn upgrade_components(
    tonk: &TonkState,
    key: &str,
    session: &crate::reactor::BranchSession,
) -> Result<bool, RepositoryError> {
    upgrade_components_with(tonk, key, session, super::library::Successors::SHIPPED).await
}

/// [`upgrade_components`], each component following the successor
/// `successors` lists for its source.
async fn upgrade_components_with(
    tonk: &TonkState,
    key: &str,
    session: &crate::reactor::BranchSession,
    successors: super::library::Successors,
) -> Result<bool, RepositoryError> {
    let components: Vec<InstalledSeed> = installed_seeds(tonk, session)
        .await
        .map_err(|e| RepositoryError::Internal(format!("read seed record: {e}")))?
        .into_iter()
        .filter(|seed| lineage(&seed.source) != "main")
        .collect();
    let mut upgraded = false;
    for component in components {
        let source = successors.shipped(&component.source).to_owned();
        let library = fetch_library_document(&source)
            .await
            .map_err(|e| RepositoryError::Internal(format!("fetch '{source}': {e}")))?;
        upgraded |=
            install_seed_from(tonk, key, session, component, &source, library, successors).await?;
    }
    Ok(upgraded)
}

/// Install the library component at `source` into the branch `branch` of
/// space `key`, or bring the installed one up to the shipped version. A
/// component is an install of its own beside the space's main seed (see
/// [`lineage`]): recorded, upgraded on mount and reverted like a seed, with
/// any number installed at once. `Ok(false)` when it is installed and
/// current.
pub(super) async fn install_component(
    tonk: &TonkState,
    key: &str,
    branch: &str,
    source: &str,
) -> Result<bool, RepositoryError> {
    let library = fetch_library_document(source)
        .await
        .map_err(|e| RepositoryError::Internal(format!("fetch '{source}': {e}")))?;
    let session = tonk
        .reactor
        .repository(key)
        .branch(branch)
        .acquire(&tonk.operator)
        .await
        .map_err(|e| RepositoryError::Internal(format!("open '{key}' branch '{branch}': {e}")))?;
    let current = read_installed_seed_in(tonk, &session, lineage(source))
        .await
        .map_err(|e| RepositoryError::Internal(format!("read seed record: {e}")))?;
    match current {
        Some(current) => {
            install_seed_from(
                tonk,
                key,
                &session,
                current,
                source,
                library,
                super::library::Successors::SHIPPED,
            )
            .await
        }
        None => {
            install_fresh_from(tonk, key, branch, source, &library, &[]).await?;
            Ok(true)
        }
    }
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
    // Replicas exist under either key spelling — legacy mounts used the
    // bare suffix, newer ones the full did:key URI — so try the given
    // spelling and fall back to the other before reporting a miss.
    let (key, session) = match tonk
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
/// install the new one, and record what was installed.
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
/// [`library_claims`]), and commit-time induction runs over it: the routes
/// and the space home it ships as commands are written only where the space
/// has not written its own, in the install commit with the rest. [`uninstall_claims`] is what the uninstall reverts; the space's own
/// facts are never among them.
#[cfg(test)]
async fn install_seed(
    tonk: &TonkState,
    key: &str,
    session: &crate::reactor::BranchSession,
    current: InstalledSeed,
    library: String,
) -> Result<bool, RepositoryError> {
    let source = current.source.clone();
    install_seed_from(
        tonk,
        key,
        session,
        current,
        &source,
        library,
        super::library::Successors::SHIPPED,
    )
    .await
}

/// [`install_seed`] for `library` fetched from `source`, which may be
/// another document than the one `current` was installed from: the
/// successor of a YAML document (see [`super::library::SUCCESSORS`]). The
/// install reverts what `current` installed and records `source`, so the
/// lineage runs one library, the successor. `successors` resolves what the
/// space's other installs declare (see [`declared_by`]).
async fn install_seed_from(
    tonk: &TonkState,
    key: &str,
    session: &crate::reactor::BranchSession,
    current: InstalledSeed,
    source: &str,
    library: String,
    successors: super::library::Successors,
) -> Result<bool, RepositoryError> {
    if lineage(source) != lineage(&current.source) {
        return Err(RepositoryError::Internal(format!(
            "'{source}' cannot replace '{}': they are installs of different libraries",
            current.source
        )));
    }
    let shipped = super::library::version_of(source, &library).await;
    if current.seed.to_string() == shipped {
        return Ok(false);
    }
    let install = install_claims_for(tonk, source, &library).await?;
    let subject = space_entity(key)?;

    // The writer lock the evaluate path takes, so another committer lines up
    // behind the three commits. A sync can still advance the head before the
    // publish. The record is then read again, because the commit that won may
    // be another member's upgrade.
    let _committing = session.transactor().lock().await;
    // Read the record again under the lock: an upgrade that held it first
    // may have moved the space already, and uninstalling from the record
    // read before would revert an install the space no longer runs.
    let in_lineage = lineage(&current.source).to_owned();
    let Some(mut current) = read_installed_seed_in(tonk, session, &in_lineage)
        .await
        .map_err(|e| RepositoryError::Internal(format!("read seed record: {e}")))?
    else {
        return Ok(false);
    };
    if current.seed.to_string() == shipped {
        return Ok(false);
    }
    let mut attempt = 0;
    loop {
        let uninstall = uninstall_claims(tonk, session, &current, &subject, successors).await?;
        let prior = current.seed.to_string();
        let record = |installed: &dialog_corpus::history::Version| {
            installed_seed_facts(&shipped, source, &prior, installed)
        };
        match stage_reinstall(tonk, session, &uninstall, &install, &record, &[]).await {
            Ok(moves) => {
                log!(
                    "seed upgrade: '{key}' moves from {prior} to {shipped}: reverted {}, installed {}, re-keyed {} identities",
                    uninstall.len(),
                    install.durable.len(),
                    moves.len()
                );
                rekey_sites(tonk, session, &moves).await;
                break;
            }
            Err(error) => {
                retry_after_race(tonk, key, session, &mut attempt, error).await?;
                match read_installed_seed_in(tonk, session, &in_lineage)
                    .await
                    .map_err(|e| RepositoryError::Internal(format!("read seed record: {e}")))?
                {
                    Some(fresh) if fresh.seed.to_string() != shipped => current = fresh,
                    _ => return Ok(false),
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
    library: &str,
    own: &[super::claim::RawClaim],
) -> Result<(), RepositoryError> {
    install_fresh_from(tonk, key, branch, standard_library_url(), library, own).await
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
    let source = standard_library_url();
    let library = fetch_library_document(source)
        .await
        .map_err(|e| RepositoryError::Internal(format!("fetch '{source}': {e}")))?;
    install_fresh_seed(tonk, key, branch, &library, &[]).await
}

/// [`install_fresh_seed`] for a library fetched from `source`, recorded as
/// that source's first install: the main seed's, or a component's (see
/// [`lineage`]).
pub(super) async fn install_fresh_from(
    tonk: &TonkState,
    key: &str,
    branch: &str,
    source: &str,
    library: &str,
    own: &[super::claim::RawClaim],
) -> Result<(), RepositoryError> {
    let install = install_claims_for(tonk, source, library).await?;
    let seed = super::library::version_of(source, library).await;
    let reference = tonk.reactor.repository(key).branch(branch);
    // The install commits through the session's handle, not the reactor's
    // commit, so the once-per-process move of a branch an earlier release
    // wrote runs here.
    reference.migrate_once(&tonk.operator).await.map_err(|e| {
        RepositoryError::Internal(format!("migrate '{key}' branch '{branch}': {e}"))
    })?;
    let session = reference
        .acquire(&tonk.operator)
        .await
        .map_err(|e| RepositoryError::Internal(format!("open '{key}' branch '{branch}': {e}")))?;
    let _committing = session.transactor().lock().await;
    let record = |installed: &dialog_corpus::history::Version| {
        installed_seed_facts(&seed, source, SEED_NONE, installed)
    };
    let mut attempt = 0;
    while let Err(error) = stage_reinstall(tonk, &session, &[], &install, &record, own).await {
        retry_after_race(tonk, key, &session, &mut attempt, error).await?;
    }
    session.poll(&tonk.operator).await;
    Ok(())
}

/// Stage `uninstall`, then `install`, then the record `record` writes for the
/// install's version together with `own`, and publish the three at once.
///
/// The uninstall commit is skipped when there is nothing to revert, as on a
/// space's first install. An upgrade also re-keys, in the record's commit,
/// what the space wrote itself about an attribute or concept the library
/// declared under an earlier identity (see [`identity`]), and returns each
/// identity it moved.
async fn stage_reinstall(
    tonk: &TonkState,
    session: &crate::reactor::BranchSession,
    uninstall: &[super::claim::RawClaim],
    install: &LibraryClaims,
    record: super::evaluate::SeedRecord<'_>,
    own: &[super::claim::RawClaim],
) -> Result<Vec<(dialog_corpus::Entity, dialog_corpus::Entity)>, dialog_repository::CommitError> {
    let operator = &tonk.operator;
    let mut first = session.handle().transaction();
    let installed = if uninstall.is_empty() {
        with_library(first, install)
            .commit()
            .perform(operator)
            .await?
    } else {
        for claim in uninstall {
            first = first.retract(claim.clone());
        }
        let reverted = first.commit().perform(operator).await?;
        with_library(reverted.transaction(), install)
            .commit()
            .perform(operator)
            .await?
    };
    let version = installed.version();
    let rekey = if uninstall.is_empty() {
        None
    } else {
        let declared: std::collections::HashSet<dialog_corpus::Entity> = install
            .durable
            .iter()
            .map(|claim| claim.of.clone())
            .collect();
        let rekeyed = match identity::moves(tonk, &installed, &declared).await {
            Ok(moves) if moves.is_empty() => Ok(None),
            Ok(moves) => identity::rekey(tonk, &installed, moves).await.map(Some),
            Err(error) => Err(error),
        };
        rekeyed.unwrap_or_else(|error| {
            log!("seed upgrade: re-keying earlier identities skipped: {error}");
            None
        })
    };
    let mut last = installed.transaction();
    for instruction in record(&version) {
        last = match instruction {
            dialog_corpus::Instruction::Assert(artifact, _) => {
                last.assert(super::claim::RawClaim {
                    the: artifact.the,
                    of: artifact.of,
                    is: artifact.is,
                    policy: dialog_corpus::Cardinality::Many,
                })
            }
            dialog_corpus::Instruction::Retract(artifact) => last.retract(super::claim::RawClaim {
                the: artifact.the,
                of: artifact.of,
                is: artifact.is,
                policy: dialog_corpus::Cardinality::Many,
            }),
        };
    }
    for claim in own {
        last = last.assert(claim.clone());
    }
    let mut moves = Vec::new();
    if let Some(rekey) = rekey {
        for claim in rekey.retract {
            last = last.retract(claim);
        }
        for claim in rekey.assert {
            last = last.assert(claim);
        }
        moves = rekey.moves;
    }
    last.commit()
        .perform(operator)
        .await?
        .publish()
        .perform(operator)
        .await?;
    Ok(moves)
}

/// Point every open tab on `session` whose route concept an upgrade moved at
/// the concept's current identity. A tab stamped before the upgrade names the
/// concept the uninstall withdrew, and would report it missing until reload.
async fn rekey_sites(
    tonk: &TonkState,
    session: &crate::reactor::BranchSession,
    moves: &[(dialog_corpus::Entity, dialog_corpus::Entity)],
) {
    if moves.is_empty() {
        return;
    }
    let current: HashMap<_, _> = moves.iter().cloned().collect();
    let sites: Vec<tonk_schema::Site> = match session
        .handle()
        .query()
        .select(Query::<tonk_schema::Site> {
            this: Term::var("this"),
            path: Term::var("path"),
            anchor: Term::var("anchor"),
            space: Term::var("space"),
            branch: Term::var("branch"),
            branch_entity: Term::var("branch_entity"),
            replica: Term::var("replica"),
            route: Term::var("route"),
            concept: Term::var("concept"),
            profile_branch: Term::var("profile_branch"),
        })
        .perform(&tonk.operator)
        .try_vec()
        .await
    {
        Ok(sites) => sites,
        Err(error) => {
            log!("seed upgrade: open tabs not re-keyed: {error:?}");
            return;
        }
    };
    for site in sites {
        if let Some(now) = current.get(&site.concept.0) {
            session.state.assert_overlay(super::claim::RawClaim {
                the: dialog_query::the!("xyz.tonk.site/concept").into(),
                of: site.this,
                is: dialog_corpus::Value::Entity(now.clone()),
                policy: dialog_corpus::Cardinality::One,
            });
        }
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

/// `transaction` with `install`'s claims asserted and its commands
/// dispatched: commit-time induction reads the commands, and the commit keeps
/// only what the rules they trigger write.
fn with_library<Line: dialog_repository::Line>(
    mut transaction: dialog_repository::Transaction<Line>,
    install: &LibraryClaims,
) -> dialog_repository::Transaction<Line> {
    for claim in &install.durable {
        transaction = transaction.assert(claim.clone());
    }
    for command in &install.transient {
        transaction = transaction.dispatch(command.clone());
    }
    transaction
}

/// The record of an install at `installed`: the seed and its source
/// ([`tonk_schema::SeedAvailable`]), and the seed it replaced and the
/// version of its install commit ([`tonk_schema::SeedInstall`]).
///
/// Never [`tonk_schema::SeedInstalled`]: releases from before read only that
/// to find the install to upgrade, so a worker from one of them leaves a
/// space recorded this way alone.
fn installed_seed_facts(
    seed: &str,
    source: &str,
    prior: &str,
    installed: &dialog_corpus::history::Version,
) -> Vec<dialog_corpus::Instruction> {
    use dialog_corpus::Statement as _;

    let (Ok(this), Ok(prior)) = (
        seed.parse::<dialog_corpus::Entity>(),
        prior.parse::<dialog_corpus::Entity>(),
    ) else {
        log!("seed record: '{seed}' or '{prior}' is not an entity");
        return Vec::new();
    };
    let mut changes = dialog_corpus::Changes::new();
    tonk_schema::SeedAvailable {
        this: this.clone(),
        source: tonk_schema::domain::seed::Source(source.to_owned()),
        replaces: tonk_schema::domain::seed::Replaces(prior.clone()),
    }
    .assert(&mut changes);
    tonk_schema::SeedInstall {
        this,
        prior: tonk_schema::domain::seed::Prior(prior),
        version: tonk_schema::domain::seed::InstallVersion(encode_seed_version(installed)),
    }
    .assert(&mut changes);
    changes.into_instructions()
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
async fn uninstall_claims(
    tonk: &TonkState,
    session: &crate::reactor::BranchSession,
    current: &InstalledSeed,
    subject: &dialog_corpus::Entity,
    successors: super::library::Successors,
) -> Result<Vec<super::claim::RawClaim>, RepositoryError> {
    let versions = if current.complete {
        vec![current.version.clone()]
    } else {
        recorded_install_versions(tonk, session, &current.source).await?
    };
    let in_lineage = lineage(&current.source).to_owned();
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
        for claim in declared_by(tonk, &other, successors).await {
            seen.insert(claim_identity(&claim));
        }
    }
    let mut claims = Vec::new();
    for version in &versions {
        for claim in assertions_at_version(tonk, session, version).await? {
            if &claim.of == subject || claim.the.as_str().starts_with(SEED_RECORD_PREFIX) {
                continue;
            }
            if seen.insert(claim_identity(&claim)) {
                claims.push(claim);
            }
        }
    }
    if !current.complete {
        for claim in live_claims(tonk, session, &LEGACY_ROUTES).await? {
            if seen.insert(claim_identity(&claim)) {
                claims.push(claim);
            }
        }
    }
    claims.extend(live_install_records_in(tonk, session, &in_lineage).await?);
    Ok(claims)
}

/// What the library an install was fetched from declares, as this worker
/// ships it: the document `successors` resolves its source to, which is
/// what that install runs once the same mount has moved it too. Empty when
/// it cannot be read (a seed whose source is offline): an upgrade of another
/// library then protects less, and goes on.
///
/// The sounder source is what that install actually asserted, read from
/// the branch's history (its install commit's assertions, as
/// [`uninstall_claims`] reads them for the install it reverts), since a
/// document re-read now can differ from what the space holds. It is not
/// read so yet because an install commit records only what it changed: a
/// component installed after core holds none of what core asserted first,
/// though it relies on it, so the history alone protects less than the
/// document does. Reading both is the change that closes this.
async fn declared_by(
    tonk: &TonkState,
    seed: &InstalledSeed,
    successors: super::library::Successors,
) -> Vec<super::claim::RawClaim> {
    let source = successors.shipped(&seed.source);
    let library = match fetch_library_document(source).await {
        Ok(library) => library,
        Err(error) => {
            log!("seed upgrade: '{source}' unreadable, not protected: {error}");
            return Vec::new();
        }
    };
    match install_claims_for(tonk, source, &library).await {
        Ok(claims) => claims.durable,
        Err(error) => {
            log!("seed upgrade: '{source}' unanalyzable, not protected: {error}");
            Vec::new()
        }
    }
}

/// The routes the space library pinned to fixed entities before it shipped
/// routes as defaults. A space whose installs recorded only what changed can
/// still hold them, where they would read as routes the space wrote and
/// shadow the defaults. The router counts them as the library's until the
/// upgrade withdraws them.
pub(super) const LEGACY_ROUTES: [&str; 4] = [
    "id:tonk:route/space",
    "id:tonk:route/adhoc",
    "id:tonk:route/artifact",
    "id:tonk:route/directory",
];

/// Every claim currently on `entities`.
async fn live_claims(
    tonk: &TonkState,
    session: &crate::reactor::BranchSession,
    entities: &[&str],
) -> Result<Vec<super::claim::RawClaim>, RepositoryError> {
    use dialog_corpus::Selector;
    use futures_util::StreamExt as _;

    let mut claims = Vec::new();
    for entity in entities {
        let entity: dialog_corpus::Entity = entity
            .parse()
            .map_err(|e| RepositoryError::Internal(format!("'{entity}' is not an entity: {e}")))?;
        let stream = session
            .handle()
            .claims()
            .select(Selector::new().of(entity))
            .perform(&tonk.operator)
            .await
            .map_err(|e| RepositoryError::Internal(format!("read legacy routes: {e}")))?;
        tokio::pin!(stream);
        while let Some(found) = stream.next().await {
            let found = found
                .map_err(|e| RepositoryError::Internal(format!("read legacy route: {e}")))?
                .to_owned()
                .map_err(|e| RepositoryError::Internal(format!("read legacy route: {e:?}")))?;
            claims.push(super::claim::RawClaim {
                the: found.the,
                of: found.of,
                is: found.is,
                policy: dialog_corpus::Cardinality::Many,
            });
        }
    }
    Ok(claims)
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
const SEED_RECORD_PREFIX: &str = "xyz.tonk.seed/";

/// Retract everything the seed installed at `version` asserted, as claims
/// ride the same batch that installs its replacement — the replay upgrades
/// ran before ownership was read from the whole install chain. Tests use it
/// to recreate the spaces those upgrades left behind.
#[cfg(test)]
///
/// A revision's history is a changelog: every claim it wrote, with its
/// polarity. Inverting only its ASSERTIONS is load-bearing — a seed
/// install also carries the retractions of the seed before it, and
/// replaying those inverted would restore the version before last.
async fn prior_seed_retractions(
    tonk: &TonkState,
    session: &dialog_reactor::BranchSession,
    version: &str,
) -> Result<Vec<super::claim::RawClaim>, RepositoryError> {
    assertions_at_version(tonk, session, version).await
}

/// Materialize every assertion written by one recorded seed commit.
async fn assertions_at_version(
    tonk: &TonkState,
    session: &dialog_reactor::BranchSession,
    version: &str,
) -> Result<Vec<super::claim::RawClaim>, RepositoryError> {
    use futures_util::StreamExt as _;

    let Some(version) = decode_seed_version(version) else {
        return Err(RepositoryError::Internal(format!(
            "seed version '{version}' does not decode"
        )));
    };

    let history = session.handle().history(&tonk.operator);
    let records = history.select(version);
    tokio::pin!(records);

    let mut claims = Vec::new();
    while let Some(record) = records.next().await {
        let (_, record) =
            record.map_err(|e| RepositoryError::Internal(format!("read seed history: {e}")))?;
        if !record.is_assertion() {
            continue;
        }
        let claim = record.claim();
        claims.push(super::claim::RawClaim {
            the: claim.the.clone(),
            of: claim.of.clone(),
            is: claim.is.clone(),
            policy: dialog_corpus::Cardinality::Many,
        });
    }
    Ok(claims)
}

/// A revision's version, encoded for the record.
///
/// The version's KEY BYTES, not its entity: the entity is a blake3 hash
/// with no way back, while the key bytes round-trip through
/// `Version::from_key_bytes`. Storing the entity meant hunting the branch
/// log for a matching revision, which only works while the install is
/// still recent.
pub(crate) fn encode_seed_version(version: &dialog_corpus::history::Version) -> String {
    use base58::ToBase58 as _;

    version.key_bytes().to_base58()
}

/// The inverse of [`encode_seed_version`].
fn decode_seed_version(encoded: &str) -> Option<dialog_corpus::history::Version> {
    use base58::FromBase58 as _;

    let bytes = encoded.from_base58().ok()?;
    dialog_corpus::history::Version::from_key_bytes(&bytes).ok()
}

/// The facts recording a seed install: identity and source
/// (`seed/available`), plus what it replaced and the version it committed
/// at (`seed/installed`).
///
/// Two concepts on ONE entity. `seed/available` says the seed exists and
/// where its bytes came from — true of a seed a check merely found, which
/// is why it carries no install fields. `seed/installed` adds them, and
/// its presence is what "this space is running it" means.
///
/// The version is the whole record of WHAT it installed. A revision's
/// history is a changelog — every claim it wrote, with its polarity — so
/// an upgrade reads the prior seed's version and inverts its assertions
/// rather than consulting a per-component tag. Tagging each definition
/// meant naming heads whose identity is content-derived, which the source
/// cannot do.
///
/// The version names the commit these facts are asserted ALONGSIDE, not
/// the one they ride in: the library stages first, its minted version is
/// read off the batch, and this record commits as the next link. One
/// publish makes both visible, so a reader never sees a library without
/// its record.
pub(crate) fn seed_record_facts(
    seed: &str,
    url: &str,
    prior: &str,
    replaces: &str,
    version: &str,
) -> Vec<dialog_corpus::Instruction> {
    use dialog_corpus::Statement as _;

    let (Ok(seed), Ok(prior), Ok(replaces)) = (
        seed.parse::<dialog_corpus::Entity>(),
        prior.parse::<dialog_corpus::Entity>(),
        replaces.parse::<dialog_corpus::Entity>(),
    ) else {
        log!("seed record: '{seed}', '{prior}' or '{replaces}' is not an entity");
        return Vec::new();
    };

    let mut changes = dialog_corpus::Changes::new();
    tonk_schema::SeedAvailable {
        this: seed.clone(),
        source: tonk_schema::domain::seed::Source(url.to_owned()),
        replaces: tonk_schema::domain::seed::Replaces(replaces),
    }
    .assert(&mut changes);
    tonk_schema::SeedInstalled {
        this: seed,
        prior: tonk_schema::domain::seed::Prior(prior),
        version: tonk_schema::domain::seed::Version(version.to_owned()),
    }
    .assert(&mut changes);
    changes.into_instructions()
}

/// The version a document that includes nothing is recorded under, as
/// [`super::library::version`] gives it.
#[cfg(test)]
fn seed_version(source: &str) -> String {
    format!("seed:{}", blake3::hash(source.as_bytes()).to_hex())
}

/// The entity standing for "no seed yet" — what a first install records as
/// its predecessor, so `prior` is present on every seed rather than absent
/// on the first.
const SEED_NONE: &str = "seed:none";

/// Fetch the standard-library notation document from the served
/// asset, sidestepping the HTTP cache so an edited library is seen
/// the moment it's re-copied into the dist (rather than a stale
/// cached copy). The fetch is issued from the service-worker scope,
/// so it bypasses the SW's own `onfetch` handler per spec.
///
/// A missing or unreadable library is a deployment fault, not a
/// client fault: surfaced as an internal error so repository
/// creation fails loudly rather than seeding an empty repo.
#[cfg(all(
    target_arch = "wasm32",
    target_os = "unknown",
    not(feature = "hosted-writer")
))]
pub(super) async fn fetch_standard_library(url: &str) -> Result<String, TonkWorkerError> {
    String::from_utf8(fetch_library_bytes(url).await?)
        .map_err(|_| TonkWorkerError::Internal(format!("library {url} is not UTF-8 text")))
}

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
    let buffer = JsFuture::from(
        response
            .array_buffer()
            .map_err(|e| TonkWorkerError::Internal(format!("library arrayBuffer(): {e:?}")))?,
    )
    .await
    .map_err(|e| TonkWorkerError::Internal(format!("library body: {e:?}")))?;
    Ok(js_sys::Uint8Array::new(&buffer).to_vec())
}

/// Wasm profile-library tests run in the pooled browser harness rather than the
/// installed Tonk service-worker scope. Supply the checked-in profile bytes for
/// this acquisition only, leaving ordinary library fetches to exercise their
/// existing failure behavior in that harness.
#[cfg(all(target_arch = "wasm32", target_os = "unknown", test))]
async fn fetch_profile_library(url: &str) -> Result<String, TonkWorkerError> {
    embedded_standard_library(url)
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown", test)))]
async fn fetch_profile_library(url: &str) -> Result<String, TonkWorkerError> {
    fetch_standard_library(url).await
}

/// A shipped library document that installed components are read from:
/// installing or updating one, and what one declares when another library
/// upgrades. Wasm tests run outside the service-worker scope the fetch
/// needs, so they read the checked-in bytes, as [`fetch_profile_library`]
/// does.
#[cfg(all(target_arch = "wasm32", target_os = "unknown", test))]
async fn fetch_library_document(url: &str) -> Result<String, TonkWorkerError> {
    embedded_standard_library(url)
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown", test)))]
async fn fetch_library_document(url: &str) -> Result<String, TonkWorkerError> {
    fetch_standard_library(url).await
}

/// Native and hosted workers have no served asset directory. The documents
/// the browser fetches from its service worker are compiled in from
/// `tonk-core/assets/library/` — the identical files the dist copies,
/// and the same embedding the CLI uses (`tonk-cli/src/site.rs`).
#[cfg(not(all(
    target_arch = "wasm32",
    target_os = "unknown",
    not(feature = "hosted-writer")
)))]
pub(super) async fn fetch_standard_library(url: &str) -> Result<String, TonkWorkerError> {
    embedded_standard_library(url)
}

#[cfg(any(
    not(all(
        target_arch = "wasm32",
        target_os = "unknown",
        not(feature = "hosted-writer")
    )),
    test
))]
fn embedded_standard_library(url: &str) -> Result<String, TonkWorkerError> {
    #[cfg(test)]
    if let Some(text) = test_library_document(url) {
        return Ok(text.to_owned());
    }
    // Every top-level library document, YAML and notation alike, is
    // compiled in by `tonk-library`, so a document added to the library
    // ships to every host without a list here to keep in step with it.
    url.strip_prefix("/library/")
        .filter(|file| !file.contains('/'))
        .and_then(tonk_library::document)
        .map(str::to_owned)
        .or_else(|| embedded_language(url))
        .ok_or_else(|| TonkWorkerError::Internal(format!("no embedded library for '{url}'")))
}

/// Library documents only tests ship: the probe library, written in YAML
/// and in the notation, that the seed-upgrade tests move spaces between.
#[cfg(test)]
fn test_library_document(url: &str) -> Option<&'static str> {
    match url {
        "/library/probe.yaml" => Some(include_str!("../../tests/fixtures/library/probe.yaml")),
        "/library/probe.clj" => Some(include_str!("../../tests/fixtures/library/probe.clj")),
        _ => None,
    }
}

/// A language (`library::LANGUAGES`): generated, in a subdirectory of the
/// library; `tonk-library` bundles every document there.
#[cfg(not(all(
    target_arch = "wasm32",
    target_os = "unknown",
    not(feature = "hosted-writer")
)))]
fn embedded_language(url: &str) -> Option<String> {
    let path = url
        .strip_prefix("/library/")
        .filter(|path| path.starts_with(super::library::LANGUAGES))?;
    let bytes = tonk_library::Bundled.get(&tonk_library::location(path))?;
    String::from_utf8(bytes.to_vec()).ok()
}

/// The wasm tests embed no bundled library: a service worker fetches the
/// served one.
#[cfg(all(
    target_arch = "wasm32",
    target_os = "unknown",
    not(feature = "hosted-writer")
))]
fn embedded_language(_url: &str) -> Option<String> {
    None
}

#[cfg(all(test, not(all(target_arch = "wasm32", target_os = "unknown"))))]
mod embedded_library_tests {
    /// Every component a space can install is embedded for hosts that
    /// cannot fetch the library, so installing one works on the CLI and in
    /// native tests as it does in the browser.
    #[dialog_common::test]
    fn every_installable_component_is_embedded() {
        for name in super::super::library::COMPONENTS {
            let url = format!("/library/{name}.yaml");
            assert!(
                super::embedded_standard_library(&url).is_ok(),
                "{url} is installable but not embedded"
            );
        }
    }

    /// Every library document is embedded, notation (`.clj`) documents
    /// among them, so a host without the served library installs any one
    /// it names, as the browser does.
    #[dialog_common::test]
    fn every_notation_document_is_embedded() {
        for file in [
            "core.clj",
            "notebook.clj",
            "notebook-views.clj",
            "issue.clj",
        ] {
            let url = format!("/library/{file}");
            assert!(
                super::embedded_standard_library(&url).is_ok(),
                "{url} ships but is not embedded"
            );
        }
    }

    /// A document that does not ship is an error, not an empty library.
    #[dialog_common::test]
    fn a_missing_document_is_an_error() {
        for url in [
            "/library/missing.clj",
            "/library/../core.yaml",
            "core.yaml",
            "/library/language",
        ] {
            assert!(
                super::embedded_standard_library(url).is_err(),
                "{url} is not a library document"
            );
        }
    }
}

/// Build the notation document asserting the repository's own
/// `tonk/repository` name, keyed by the subject DID.
///
/// Releases before installs were complete concatenated it into the scaffold
/// body, so the name landed in the install commit an upgrade then reverted.
/// A new space's name now rides its install's record commit (see
/// [`repository_name_claims`]); tests use this to create spaces the way
/// those releases did.
#[cfg(test)]
pub(super) fn repository_name_body(
    subject: &Did,
    display_name: &str,
    description: Option<&str>,
) -> Result<String, RepositoryError> {
    // `name` is a JSON string so any character in the user-typed label
    // (quotes, colons, newlines) is carried verbatim rather than
    // breaking the notation.
    let name = serde_json::to_string(display_name)
        .map_err(|e| RepositoryError::Internal(format!("encode repository name: {e}")))?;
    let mut body = format!(
        "tonk/repository!:\n  this: {subject}\n  name: {name}\n",
        subject = subject.as_str(),
    );
    if let Some(description) = description.map(str::trim).filter(|value| !value.is_empty()) {
        let description = serde_json::to_string(description).map_err(|e| {
            RepositoryError::Internal(format!("encode repository description: {e}"))
        })?;
        body.push_str(&format!("  description: {description}\n"));
    }
    Ok(body)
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
    if let Err(error) = dialog_reactor::migrate(meta, &tonk.operator).await {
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
    tonk.reactor
        .profile_repository()
        .branch(&tonk.active_branch)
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
    let acquire = tonk.profile_library.acquire(tonk);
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
    let prepared = tonk.profile_library.acquire(tonk).await?;
    reconcile_prepared_profile_library(tonk, prepared).await
}

/// The version of every commit that installed a library from `source` on
/// this branch, in changelog order, retired records included. Either
/// spelling of a document counts (see [`super::library::document`]): a
/// lineage moved from a YAML document to its notation port still reverts
/// what the YAML installed.
///
/// Read from the branch's own history: each install records its version
/// as a fact on the seed's entity, and a retired record's assertion is
/// still in the changelog even though the fact is gone.
async fn recorded_install_versions(
    tonk: &TonkState,
    session: &dialog_reactor::BranchSession,
    source: &str,
) -> Result<Vec<String>, RepositoryError> {
    use dialog_corpus::history::HistorySelector;
    use futures_util::StreamExt as _;

    let history = session.handle().history(&tonk.operator);
    let records = history.select(HistorySelector::All);
    tokio::pin!(records);

    let mut sources: std::collections::HashMap<String, String> = std::collections::HashMap::new();
    let mut versions: Vec<(String, String)> = Vec::new();
    while let Some(record) = records.next().await {
        let (_, record) = record
            .map_err(|e| RepositoryError::Internal(format!("read library install history: {e}")))?;
        if !record.is_assertion() {
            continue;
        }
        let claim = record.claim();
        match (claim.the.as_str(), &claim.is) {
            ("xyz.tonk.seed/source", dialog_corpus::Value::String(source)) => {
                sources.insert(claim.of.to_string(), source.clone());
            }
            (
                "xyz.tonk.seed/version" | "xyz.tonk.seed/install-version",
                dialog_corpus::Value::String(version),
            ) => {
                versions.push((claim.of.to_string(), version.clone()));
            }
            _ => {}
        }
    }
    Ok(versions
        .into_iter()
        .filter(|(seed, _)| {
            sources.get(seed).is_some_and(|recorded| {
                super::library::document(recorded) == super::library::document(source)
            })
        })
        .map(|(_, version)| version)
        .collect())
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
    for version in recorded_install_versions(tonk, &session, PROFILE_LIBRARY_URL).await? {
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
    }
    let retracted = RetractedLibrary {
        installations: installations.len(),
        claims: claims.len(),
    };
    let mut transaction = tonk
        .reactor
        .profile_repository()
        .branch(&tonk.active_branch)
        .transaction();
    for claim in claims {
        transaction = transaction.retract(claim);
    }
    transaction
        .commit()
        .perform(&tonk.operator)
        .await
        .map_err(|error| {
            RepositoryError::Internal(format!("retract the local profile library: {error}"))
        })?;
    Ok(retracted)
}

/// Parse, analyze, and lower a self-contained YAML profile-library document
/// into the complete desired assertion set, as the shipped
/// [`PROFILE_LIBRARY_URL`]. See [`library_assertions`].
async fn prepare_profile_library(
    library: String,
) -> Result<PreparedProfileLibrary, RepositoryError> {
    let target = super::library::version(&library).await;
    let assertions = library_assertions(&library, "profile library").await?;
    Ok(PreparedProfileLibrary {
        url: PROFILE_LIBRARY_URL.to_owned(),
        source: library,
        target,
        assertions,
    })
}

/// [`prepare_profile_library`] for the document fetched from `url`, which
/// may be written in the dialog notation (`.clj`): then it is lowered by
/// the notation, as a main seed is.
async fn prepare_profile_library_from(
    tonk: &TonkState,
    url: &str,
    library: String,
) -> Result<PreparedProfileLibrary, RepositoryError> {
    if !super::library::is_notation(url) {
        let mut prepared = prepare_profile_library(library).await?;
        prepared.url = url.to_owned();
        return Ok(prepared);
    }
    let target = super::library::version_of(url, &library).await;
    let lowered = notation_library_claims_alone(tonk, url, &library).await?;
    // GAP: the profile is reconciled by evaluating its YAML document over
    // the desired claims, and that evaluation is what dispatches the
    // commands a YAML profile library issues (its routes). A notation
    // document is not evaluated there, so a command it issues would be
    // dropped; it is refused instead, until the reconcile dispatches the
    // lowered commands itself.
    if !lowered.transient.is_empty() {
        return Err(RepositoryError::Internal(format!(
            "{url}: a profile library in the notation issues {} commands, which the profile \
             reconcile cannot dispatch yet",
            lowered.transient.len()
        )));
    }
    Ok(PreparedProfileLibrary {
        url: url.to_owned(),
        // The reconcile evaluates a YAML document over the desired
        // claims, and the notation's claims are all in `assertions`: the
        // document it evaluates is a query that writes nothing, since the
        // evaluator refuses an empty one.
        source: NOTATION_PROFILE_DOCUMENT.to_owned(),
        target,
        assertions: lowered.durable,
    })
}

/// Every durable claim a self-contained library document asserts; see
/// [`library_claims`].
async fn library_assertions(
    library: &str,
    what: &str,
) -> Result<Vec<super::claim::RawClaim>, RepositoryError> {
    Ok(library_claims(library, what).await?.durable)
}

/// What a self-contained library document writes when installed.
struct LibraryClaims {
    /// Claims of durable concepts, which the install commits.
    durable: Vec<super::claim::RawClaim>,
    /// Instances of transient concepts — commands such as `seed/route` —
    /// which the install dispatches into the same commit: commit-time
    /// induction reads them, and nothing keeps them.
    transient: Vec<super::claim::RawClaim>,
}

/// Every claim a self-contained library document asserts, lowered without a
/// branch source, so existing facts cannot suppress unchanged definitions
/// from the result. `Changes` preserves whether each final write used
/// cardinality-one replace semantics (`unique`) before any repository commit
/// can deduplicate it. An instance of a transient concept is a command, kept
/// apart the way evaluation keeps it apart, because a claim asserted into a
/// transaction is committed whatever its concept. `what` names the library
/// in errors.
async fn library_claims(library: &str, what: &str) -> Result<LibraryClaims, RepositoryError> {
    library_claims_after(None, library, what).await
}

/// What installing `library`, fetched from `source`, asserts: a main seed on
/// its own, a component after the core it relies on. A document in the
/// dialog notation (`.clj`) is lowered by the notation, any other as YAML.
async fn install_claims_for(
    tonk: &TonkState,
    source: &str,
    library: &str,
) -> Result<LibraryClaims, RepositoryError> {
    if !super::library::is_component_url(source) {
        if super::library::is_notation(source) {
            return notation_library_claims_alone(tonk, source, library).await;
        }
        return library_claims(library, "space library").await;
    }
    if super::library::is_notation(source) {
        return notation_claims(tonk, source, library).await;
    }
    // A YAML component is analyzed after the YAML core whatever main seed
    // the space runs: the YAML analyzer reads no notation.
    let core = fetch_library_document(STANDARD_LIBRARY_URL)
        .await
        .map_err(|e| RepositoryError::Internal(format!("fetch '{STANDARD_LIBRARY_URL}': {e}")))?;
    library_claims_after(Some(&core), library, source).await
}

/// What a component written in the dialog notation asserts, lowered by
/// `tonk_analyzer::notation` with the notation's core (`/library/core.clj`)
/// read before it for its names only. The space's core stays the one
/// installed from YAML: nothing of the notation's core is written.
async fn notation_claims(
    tonk: &TonkState,
    source: &str,
    library: &str,
) -> Result<LibraryClaims, RepositoryError> {
    const NOTATION_CORE_URL: &str = "/library/core.clj";
    let core = fetch_library_document(NOTATION_CORE_URL)
        .await
        .map_err(|e| RepositoryError::Internal(format!("fetch '{NOTATION_CORE_URL}': {e}")))?;
    lower_notation(tonk, source, &core, library).await
}

/// What a library written in the dialog notation asserts when it is a
/// space's main seed or its profile library: the whole document lowered,
/// with no core before it, since it is the core.
async fn notation_library_claims_alone(
    tonk: &TonkState,
    source: &str,
    library: &str,
) -> Result<LibraryClaims, RepositoryError> {
    lower_notation(tonk, source, "", library).await
}

/// `library`, read after `core` for its names, lowered by
/// `tonk_analyzer::notation` to what an install writes.
async fn lower_notation(
    tonk: &TonkState,
    source: &str,
    core: &str,
    library: &str,
) -> Result<LibraryClaims, RepositoryError> {
    use dialog_corpus::Instruction;

    let lowered = tonk_analyzer::notation::notation_library_claims(core, library, &tonk.operator)
        .await
        .map_err(|error| RepositoryError::Internal(format!("{source}: {error}")))?;
    // The Dialog-DB compiler refuses every view, and the back end lowers
    // a view from its description all the same; any other refusal would
    // install the library without that form, so it is an error.
    //
    // GAP: a view form is installed as nothing. How a notation library's
    // views reach a space and are kept current (the notebook's live in
    // `notebook-views.clj`, which nothing installs) is an open decision,
    // to be made with the work that draws pages from notation views. When
    // it is, the files a view is read from join the library's version
    // (`library::version_of`), so an edit to them upgrades the space.
    if let Some(form) = lowered
        .forms
        .iter()
        .find(|form| form.refused.is_some() && form.kind != "view")
    {
        return Err(RepositoryError::Internal(format!(
            "{source}: {} is refused: {}",
            form.key,
            form.refused.as_deref().unwrap_or_default()
        )));
    }
    let claims = |instructions: Vec<Instruction>| -> Vec<super::claim::RawClaim> {
        instructions
            .into_iter()
            .filter_map(|instruction| match instruction {
                Instruction::Assert(artifact, policy) => Some(super::claim::RawClaim {
                    the: artifact.the,
                    of: artifact.of,
                    is: artifact.is,
                    policy,
                }),
                Instruction::Retract(_) => None,
            })
            .collect()
    };
    Ok(LibraryClaims {
        durable: claims(lowered.durable),
        transient: claims(lowered.transient),
    })
}

/// [`library_claims`] for a library that relies on `prelude`, as a component
/// relies on core: the two are analyzed as one document, so the library's
/// references to what the prelude declares resolve, and only the library's
/// own expressions are lowered. Still without a branch source, so what the
/// branch already holds suppresses nothing.
async fn library_claims_after(
    prelude: Option<&str>,
    library: &str,
    what: &str,
) -> Result<LibraryClaims, RepositoryError> {
    use dialog_corpus::{Changes, Instruction, Statement as _};
    use dialog_query::{Parameters, Term};
    use tonk_schema::transact::{ApplicationPlan, Planner as _, Statement};

    let parse = |text| async move {
        super::library::parse(text)
            .await
            .map_err(|error| RepositoryError::Internal(format!("{what}: {error}")))
    };
    let (syntax, first) = match prelude {
        None => (parse(library).await?, 0),
        Some(prelude) => {
            let mut joined = parse(prelude).await?;
            let first = joined.expressions.len();
            joined.expressions.extend(parse(library).await?.expressions);
            (joined, first)
        }
    };
    let analyzed = tonk_analyzer::analyzer::analyze_local(&syntax)
        .map_err(|error| RepositoryError::Internal(format!("analyze {what}: {error}")))?;
    let mut bindings = Parameters::new();
    for (name, entity) in &analyzed.analysis.variables {
        bindings.insert(
            name.clone(),
            Term::Constant(dialog_corpus::Value::Entity(entity.clone())),
        );
    }

    let transient = analyzed.analysis.transient_entities();
    let mut desired = Changes::new();
    let mut commands = Changes::new();
    for planned in analyzed.analysis.statements_from(first) {
        match planned.statement {
            Statement::Assert(application) => {
                let plan = application
                    .plan(&bindings)
                    .map_err(|error| RepositoryError::Internal(format!("plan {what}: {error}")))?;
                let command = matches!(
                    &plan,
                    ApplicationPlan::Concept(concept)
                        if transient.contains(&concept.statement.predicate.this())
                );
                if command {
                    plan.assert(&mut commands);
                } else {
                    plan.assert(&mut desired);
                }
            }
            Statement::Retract(_) => {
                return Err(RepositoryError::Internal(format!(
                    "{what} desired manifest contains a retraction"
                )));
            }
        }
    }

    let claims = |changes: Changes| -> Vec<super::claim::RawClaim> {
        changes
            .into_instructions()
            .into_iter()
            .filter_map(|instruction| match instruction {
                Instruction::Assert(artifact, policy) => Some(super::claim::RawClaim {
                    the: artifact.the,
                    of: artifact.of,
                    is: artifact.is,
                    policy,
                }),
                Instruction::Retract(_) => None,
            })
            .collect()
    };
    Ok(LibraryClaims {
        durable: claims(desired),
        transient: claims(commands),
    })
}

/// Read every complete installation whose provenance is the shipped
/// profile-library document, in either spelling: `profile.yaml`, or its port
/// to the notation, `profile.clj`. Installations from other sources are
/// deliberately invisible to this operation and are never retired by it.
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
                .filter(|available| {
                    super::library::document(&available.source.0)
                        == super::library::document(PROFILE_LIBRARY_URL)
                })
                .map(|available| ProfileInstallation {
                    available,
                    installed: record.clone(),
                }),
        );
    }
    Ok(profile)
}

/// Whether every desired assertion resolves on the current branch. Owned
/// cardinality-one fields must contain exactly the desired distinct value;
/// cardinality-many fields may contain additional authored values.
async fn assertions_are_current(
    tonk: &TonkState,
    session: &dialog_reactor::BranchSession,
    assertions: &[super::claim::RawClaim],
) -> Result<bool, RepositoryError> {
    use dialog_corpus::Selector;
    use futures_util::StreamExt as _;

    let mut grouped: HashMap<
        (dialog_corpus::Entity, dialog_corpus::Relation),
        (bool, Vec<dialog_corpus::Value>),
    > = HashMap::new();
    for expected in assertions {
        let entry = grouped
            .entry((expected.of.clone(), expected.the.clone()))
            .or_insert_with(|| (false, Vec::new()));
        entry.0 |= expected.policy.elects();
        if !entry.1.contains(&expected.is) {
            entry.1.push(expected.is.clone());
        }
    }

    for ((of, the), (unique, expected)) in grouped {
        let stream = session
            .handle()
            .claims()
            .select(Selector::new().the(the).of(of))
            .perform(&tonk.operator)
            .await
            .map_err(|error| {
                RepositoryError::Internal(format!("check profile library claim: {error}"))
            })?;
        tokio::pin!(stream);
        let mut found_values = Vec::new();
        while let Some(found) = stream.next().await {
            let found = found
                .map_err(|error| {
                    RepositoryError::Internal(format!("read profile library claim: {error}"))
                })?
                .to_owned()
                .map_err(|error| {
                    RepositoryError::Internal(format!(
                        "materialize profile library claim: {error:?}"
                    ))
                })?;
            if !found_values.contains(&found.is) {
                found_values.push(found.is);
            }
        }
        let current = if unique {
            found_values.len() == 1 && expected.len() == 1 && found_values[0] == expected[0]
        } else {
            expected.iter().all(|value| found_values.contains(value))
        };
        if !current {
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

async fn current_profile_library_retractions(
    tonk: &TonkState,
    complete_provenance: &std::sync::atomic::AtomicBool,
) -> Result<Vec<super::claim::RawClaim>, RepositoryError> {
    use std::sync::atomic::Ordering;

    let session = tonk
        .reactor
        .profile_repository()
        .branch(&tonk.active_branch)
        .acquire(&tonk.operator)
        .await
        .map_err(|error| {
            RepositoryError::Internal(format!("refresh profile reconciliation plan: {error}"))
        })?;
    let installations = profile_library_installations(tonk, &session).await?;
    let mut retract = Vec::new();
    for installation in &installations {
        match assertions_at_version(tonk, &session, &installation.installed.version.0).await {
            Ok(assertions) => retract.extend(assertions),
            Err(error) => {
                complete_provenance.store(false, Ordering::Relaxed);
                log!(
                    "profile library {} has unusable provenance: {error}",
                    installation.installed.this
                );
            }
        }
        retract.extend(raw_seed_metadata(installation));
    }
    Ok(retract)
}

/// Install the supplied profile library, withdrawing only claims attributable
/// to earlier installs from the exact profile source.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) async fn reconcile_profile_library_from(
    tonk: &TonkState,
    library: String,
) -> Result<ProfileLibraryOutcome, RepositoryError> {
    let prepared = prepare_profile_library(library).await?;
    reconcile_prepared_profile_library(tonk, prepared).await
}

/// The document a profile library written in the notation is reconciled
/// with: a query over the built-in `concept`, which writes nothing. See
/// [`prepare_profile_library_from`].
const NOTATION_PROFILE_DOCUMENT: &str = "concept:\n  this: ?concept\n";

/// [`reconcile_profile_library_from`] for `library` fetched from `source`:
/// the shipped YAML document, or its port to the notation. Either spelling
/// takes over the installs the other recorded.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) async fn reconcile_profile_library_from_source(
    tonk: &TonkState,
    source: &str,
    library: String,
) -> Result<ProfileLibraryOutcome, RepositoryError> {
    let prepared = prepare_profile_library_from(tonk, source, library).await?;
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
    let tonk = state.read().await;
    let prepared = tonk
        .profile_library
        .replace_input(&tonk, library)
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
    let PreparedProfileLibrary {
        url,
        source: library,
        target,
        assertions,
    } = prepared;
    let session = tonk
        .reactor
        .profile_repository()
        .branch(&tonk.active_branch)
        .acquire(&tonk.operator)
        .await
        .map_err(|error| {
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
        && assertions_are_current(tonk, &session, &assertions).await?
    {
        tonk.profile_library.store(profile, target, revision);
        return Ok(ProfileLibraryOutcome::Unchanged);
    }

    let legacy = installations.is_empty() && has_legacy_profile_library(tonk, &session).await?;
    let complete_provenance = std::sync::atomic::AtomicBool::new(true);

    let prior = installations
        .first()
        .map(|installation| installation.installed.this.to_string())
        .unwrap_or_else(|| SEED_NONE.to_owned());
    let record = |minted: &dialog_corpus::history::Version| {
        seed_record_facts(&target, &url, &prior, &prior, &encode_seed_version(minted))
    };
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    let plan = || -> futures_util::future::LocalBoxFuture<'_, _> {
        Box::pin(async {
            current_profile_library_retractions(tonk, &complete_provenance)
                .await
                .map_err(|error| TonkWorkerError::Internal(error.to_string()))
        })
    };
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    let plan = || -> futures_util::future::BoxFuture<'_, _> {
        Box::pin(async {
            current_profile_library_retractions(tonk, &complete_provenance)
                .await
                .map_err(|error| TonkWorkerError::Internal(error.to_string()))
        })
    };
    // Onto the ACTIVE branch, which is the one the session above was
    // opened on. Every branch carries its own copy of the library: a
    // branch signed out onto, or added for another account, starts empty
    // and renders nothing until it is seeded.
    let response = super::evaluate::evaluate_profile_with_retraction_plan(
        tonk,
        &tonk.active_branch,
        library,
        &plan,
        &assertions,
        &record,
    )
    .await
    .map_err(|e| {
        RepositoryError::Internal(format!("reconcile profile library on profile branch: {e}"))
    })?;
    tonk.profile_library
        .store(profile, target, response.revision_after.clone());

    Ok(if installations.is_empty() && !legacy {
        ProfileLibraryOutcome::Installed
    } else {
        ProfileLibraryOutcome::Repaired {
            deferred_cleanup: legacy
                || !complete_provenance.load(std::sync::atomic::Ordering::Relaxed),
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

/// Scaffold regression tests: `core.yaml` makes a repository renderable
/// but seeds zero instances, so a fresh space opens on the blank canvas
/// and everything else is authored into it afterwards.
///
/// These embed the real assets via `include_str!` and seed them
/// through [`evaluate_body`] — the same `parse → analyze → commit`
/// path the worker runs at creation, minus the served-asset fetch
/// (unavailable in the wasm test scope, which is why
/// [`fetch_standard_library`] is bypassed here).
///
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

/// The create form and this handler must name the same remote attribute.
///
/// The handler reads it raw (not through the typed `CreateSpace`
/// decode) so an older, frozen profile descriptor still triggers it. That
/// tolerance cuts both ways: a renamed attribute on either side doesn't
/// fail — the fact simply never matches, the field reads as absent, and
/// the space is created missing the remote with nothing logged. Pin both
/// sides against the seeded document. Native.
#[cfg(all(test, not(all(target_arch = "wasm32", target_os = "unknown"))))]
mod form_attribute_tests {
    use super::{LEGACY_REMOTE_ATTR, REMOTE_ATTR};

    /// The document the worker seeds onto a profile branch, embedded for
    /// the same reason `tests/standard_library.rs` embeds it: CI runs from
    /// a `cargo nextest archive`, which carries no sibling data files.
    const PROFILE_LIBRARY: &str = include_str!("../../../tonk-core/assets/library/profile.yaml");

    /// The create form carries no remote, and the handler is fine with
    /// that.
    ///
    /// It used to: the Hub filled a hidden input from
    /// `<tonk-default-remote auto>`, and this test pinned the two
    /// spellings together. Then a space stopped earning its remote at
    /// creation — the worker resolves where a space syncs from the
    /// account's own registration, so a space made before anyone
    /// registers stays local until it is shared. A form that names a
    /// remote would wire one anyway, which is the behaviour
    /// `it_creates_a_local_only_space_from_the_hub_wizard` refuses.
    ///
    /// Both spellings stay readable so a frozen older descriptor that
    /// still declares the field keeps working; neither is where the
    /// answer comes from any more.
    #[test]
    fn it_declares_no_remote_on_the_create_form() {
        for attribute in [REMOTE_ATTR, LEGACY_REMOTE_ATTR] {
            assert!(
                !PROFILE_LIBRARY.contains(attribute),
                "profile.yaml declares `the: {attribute}` again — a space \
                 would wire a remote at creation instead of earning one \
                 when it is shared",
            );
        }
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod space_creation_feedback_tests {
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
        let (app, state, _lsp) =
            crate::router::api_router_with_state(super::profile_library_tests::test_state().await);
        let branch = state.read().await.active_branch.clone();
        for receipt in ["urn:uuid:rename-first", "urn:uuid:rename-unchanged"] {
            post(
                &app,
                &format!("/api/repository/profile:tonk/branch/{branch}/transact"),
                serde_json::json!({
                    "claims": [{ "op": "assert", "application": {
                        "predicate": { "kind": "transient", "concept": { "with": {
                            "name": { "the": "xyz.tonk.command.profile-rename/name", "as": "Text" }
                        } } },
                        "parameters": { "this": receipt, "name": "Ada" }
                    } }]
                }),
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

    /// A profile rename, run the way the palette runs it when `stamped`:
    /// its own `this`, stamped with when it was run and which command it is.
    fn rename(run: &str, name: &str, stamped: bool) -> serde_json::Value {
        let mut with = serde_json::json!({
            "name": { "the": "xyz.tonk.command.profile-rename/name", "as": "Text" }
        });
        let mut parameters = serde_json::json!({ "this": run, "name": name });
        if stamped {
            with["invoked-at"] =
                serde_json::json!({ "the": "xyz.tonk.command/invoked-at", "as": "Float" });
            with["invoked-concept"] =
                serde_json::json!({ "the": "xyz.tonk.command/concept", "as": "Entity" });
            parameters["invoked-at"] = serde_json::json!(1_700_000_000_000.0);
            parameters["invoked-concept"] = serde_json::json!("tonk:profile/rename");
        }
        serde_json::json!({
            "claims": [{ "op": "assert", "application": {
                "predicate": { "kind": "transient", "concept": { "with": with } },
                "parameters": parameters
            } }]
        })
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
        assert_eq!(fields["of"], "tonk:profile/rename", "{done}");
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
        assert_eq!(kept[0]["fields"]["of"], "tonk:profile/rename", "{kept}");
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
        let mut claim = tonk_worker_api::create_space_claim_json("Followed");
        let application = &mut claim["claims"][0]["application"];
        application["predicate"]["concept"]["with"]["invoked-at"] =
            serde_json::json!({ "the": "xyz.tonk.command/invoked-at", "as": "Float" });
        application["predicate"]["concept"]["with"]["invoked-concept"] =
            serde_json::json!({ "the": "xyz.tonk.command/concept", "as": "Entity" });
        application["parameters"]["this"] = run.into();
        application["parameters"]["invoked-at"] = serde_json::json!(1_700_000_000_000.0);
        application["parameters"]["invoked-concept"] = "tonk:space/create".into();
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
        let (app, state, _lsp) =
            crate::router::api_router_with_state(super::profile_library_tests::test_state().await);
        let branch = state.read().await.active_branch.clone();
        let mut claim = tonk_worker_api::create_space_claim_json("Removal test");
        claim["claims"][0]["application"]["parameters"]["this"] = "urn:uuid:removal-create".into();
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
            post(&app, &format!("/api/repository/profile:tonk/branch/{branch}/transact"), serde_json::json!({
                "claims": [{ "op": "assert", "application": {
                    "predicate": { "kind": "transient", "concept": { "with": {
                        "subject": { "the": "xyz.tonk.command.remove-space/subject", "as": "Entity" }
                    } } },
                    "parameters": { "this": receipt, "subject": subject }
                } }]
            })).await;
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
        let (app, state, _lsp) =
            crate::router::api_router_with_state(super::profile_library_tests::test_state().await);
        let branch = state.read().await.active_branch.clone();
        let receipt = "urn:uuid:creation-test";
        let mut claim = tonk_worker_api::create_space_claim_json("Untitled");
        claim["claims"][0]["application"]["parameters"]["this"] = receipt.into();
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
                "predicate": { "with": { "path": { "the": "xyz.tonk.route/path", "as": "Text" } } },
                "terms": { "this": { "?": { "name": "this" } }, "path": "/" }
            }),
        )
        .await;
        assert!(
            !routes.as_array().unwrap().is_empty(),
            "the space home route must be seeded before completion"
        );
    }
}

/// The optional-remote reader the create/enable handler uses. Native.
#[cfg(all(test, not(all(target_arch = "wasm32", target_os = "unknown"))))]
mod remote_from_facts_tests {
    use super::{DESCRIPTION_ATTR, description_from_facts, remote_from_facts};
    use dialog_corpus::{Changes, Entity, Fact, Instruction, Statement, Value};
    use dialog_query::the;

    const URL: &str = "http://127.0.0.1:8080/ucan/";

    fn artifacts(changes: Changes) -> Vec<Fact> {
        changes
            .into_instructions()
            .into_iter()
            .map(|instruction| match instruction {
                Instruction::Assert(artifact, _) | Instruction::Retract(artifact) => artifact,
            })
            .collect()
    }

    /// Seed the always-present `name` fact (the create form's required field).
    fn name_fact(changes: &mut Changes, of: &Entity) {
        the!("dom.event.current-target.elements.name/value")
            .of(of.clone())
            .is("test".to_string())
            .assert(changes);
    }

    /// A create that says nothing about opening does NOT navigate.
    ///
    /// The default matters more than the flag: every caller that is not
    /// the Hub's own form — a script, an agent, a future affordance —
    /// gets a space in the Hub without the page being yanked out from
    /// under whoever is using it.
    #[test]
    fn it_does_not_open_a_space_by_default() {
        let of: Entity = "did:key:zCreate".parse().expect("entity");
        let mut changes = Changes::new();
        name_fact(&mut changes, &of);
        assert!(
            !super::open_from_facts(&artifacts(changes)),
            "a create carrying no `open` field creates only"
        );
    }

    /// The Hub's form passes `open` as a hidden input, so it arrives as
    /// text rather than a boolean.
    #[test]
    fn it_opens_a_space_when_the_form_asks() {
        let of: Entity = "did:key:zCreate".parse().expect("entity");
        let mut changes = Changes::new();
        name_fact(&mut changes, &of);
        the!("xyz.tonk.command.create-space/open")
            .of(of)
            .is("true".to_string())
            .assert(&mut changes);
        assert!(
            super::open_from_facts(&artifacts(changes)),
            "the Hub's hidden `open=true` input navigates"
        );
    }

    /// An explicit falsehood is honoured rather than read as "present,
    /// therefore yes" — a form that binds the field but leaves it off
    /// must not navigate.
    #[test]
    fn it_honours_an_explicit_refusal_to_open() {
        for text in ["false", "0", "", "  "] {
            let of: Entity = "did:key:zCreate".parse().expect("entity");
            let mut changes = Changes::new();
            name_fact(&mut changes, &of);
            the!("xyz.tonk.command.create-space/open")
                .of(of)
                .is(text.to_string())
                .assert(&mut changes);
            assert!(
                !super::open_from_facts(&artifacts(changes)),
                "`open={text:?}` must not navigate"
            );
        }
    }

    /// The hub's inline row says `open=false`: the creator stays on the
    /// hub. A create with no `open` field still opens the space.
    #[test]
    fn it_stays_only_when_the_create_says_not_to_open() {
        let of: Entity = "did:key:zCreate".parse().expect("entity");
        let mut changes = Changes::new();
        name_fact(&mut changes, &of);
        assert!(
            !super::stays_from_facts(&artifacts(changes)),
            "a create carrying no `open` field still opens the space"
        );
        for (text, stays) in [("false", true), ("0", true), ("true", false), ("", false)] {
            let of: Entity = "did:key:zCreate".parse().expect("entity");
            let mut changes = Changes::new();
            name_fact(&mut changes, &of);
            the!("xyz.tonk.command.create-space/open")
                .of(of)
                .is(text.to_string())
                .assert(&mut changes);
            assert_eq!(
                super::stays_from_facts(&artifacts(changes)),
                stays,
                "`open={text:?}`"
            );
        }
    }

    #[test]
    fn it_reads_a_string_remote() {
        let of: Entity = "did:key:zCreate".parse().expect("entity");
        let mut changes = Changes::new();
        name_fact(&mut changes, &of);
        // `.is(String)` produces a `Value::String` — the relative-path case.
        the!("dom.event.current-target.elements.remote/value")
            .of(of)
            .is(URL.to_string())
            .assert(&mut changes);
        assert_eq!(remote_from_facts(&artifacts(changes)).as_deref(), Some(URL));
    }

    #[test]
    fn it_reads_an_entity_remote() {
        // A URL deserializes as `Value::Entity` (any string with a `:`) —
        // exactly the case a `String`-typed concept field couldn't decode,
        // which is why the handler reads the artifact directly.
        let url_value: Value = serde_json::from_str(&format!("\"{URL}\"")).unwrap();
        let url = match url_value {
            Value::Entity(entity) => entity,
            other => panic!("URL should deserialize as Entity, got {other:?}"),
        };
        let of: Entity = "did:key:zCreate".parse().expect("entity");
        let mut changes = Changes::new();
        name_fact(&mut changes, &of);
        // `.is(Entity)` produces a `Value::Entity` — the URL case.
        the!("dom.event.current-target.elements.remote/value")
            .of(of)
            .is(url)
            .assert(&mut changes);
        assert_eq!(remote_from_facts(&artifacts(changes)).as_deref(), Some(URL));
    }

    /// The attribute the app posts now. The two cases above use the DOM
    /// read path a branch seeded before the migration still asserts, so
    /// between them both spellings are covered.
    #[test]
    fn it_reads_the_commands_own_remote_attribute() {
        let of: Entity = "did:key:zCreate".parse().expect("entity");
        let mut changes = Changes::new();
        name_fact(&mut changes, &of);
        the!("xyz.tonk.command.create-space/remote")
            .of(of)
            .is(URL.to_string())
            .assert(&mut changes);
        assert_eq!(remote_from_facts(&artifacts(changes)).as_deref(), Some(URL));
    }

    #[test]
    fn it_returns_none_without_a_remote_fact() {
        let of: Entity = "did:key:zLocal".parse().expect("entity");
        let mut changes = Changes::new();
        name_fact(&mut changes, &of);
        assert!(remote_from_facts(&artifacts(changes)).is_none());
    }

    #[test]
    fn it_treats_a_blank_remote_as_none() {
        let of: Entity = "did:key:zBlank".parse().expect("entity");
        let mut changes = Changes::new();
        name_fact(&mut changes, &of);
        the!("dom.event.current-target.elements.remote/value")
            .of(of)
            .is("   ".to_string())
            .assert(&mut changes);
        assert!(remote_from_facts(&artifacts(changes)).is_none());
    }

    #[test]
    fn it_reads_and_trims_an_optional_description() {
        let of: Entity = "did:key:zDescribe".parse().expect("entity");
        let mut changes = Changes::new();
        name_fact(&mut changes, &of);
        dialog_query::the!("xyz.tonk.command.create-space/description")
            .of(of)
            .is("  Shared research notes  ".to_string())
            .assert(&mut changes);
        assert_eq!(
            description_from_facts(&artifacts(changes)).as_deref(),
            Some("Shared research notes")
        );
        assert_eq!(
            DESCRIPTION_ATTR,
            "xyz.tonk.command.create-space/description"
        );
    }

    #[test]
    fn it_treats_a_blank_description_as_absent() {
        let of: Entity = "did:key:zDescribeBlank".parse().expect("entity");
        let mut changes = Changes::new();
        name_fact(&mut changes, &of);
        dialog_query::the!("xyz.tonk.command.create-space/description")
            .of(of)
            .is("   ".to_string())
            .assert(&mut changes);
        assert!(description_from_facts(&artifacts(changes)).is_none());
    }
}

#[cfg(all(test, not(all(target_arch = "wasm32", target_os = "unknown"))))]
mod repository_description_body_tests {
    use super::repository_name_body;

    #[test]
    fn it_seeds_a_description_with_the_repository_name() {
        let subject = "did:key:zDescriptionBody".parse().expect("did");
        let body = repository_name_body(
            &subject,
            "Research \"Notebook\"",
            Some("Notes: shared\nwith the team"),
        )
        .expect("body");
        assert!(body.contains("name: \"Research \\\"Notebook\\\"\""));
        assert!(body.contains("description: \"Notes: shared\\nwith the team\""));
    }

    #[test]
    fn it_keeps_legacy_creates_description_free() {
        let subject = "did:key:zLegacyCreate".parse().expect("did");
        let body = repository_name_body(&subject, "Untitled", None).expect("body");
        assert!(!body.contains("description:"));
    }
}

/// The opportunistic invite-target reader `InviteHandler` uses. Native.
#[cfg(all(test, not(all(target_arch = "wasm32", target_os = "unknown"))))]
mod invite_space_from_facts_tests {
    use super::invite_space_from_facts;
    use dialog_corpus::{Changes, Entity, Fact, Instruction, Statement, Value};
    use dialog_query::the;

    const DID: &str = "did:key:zTargetSpace";

    fn artifacts(changes: Changes) -> Vec<Fact> {
        changes
            .into_instructions()
            .into_iter()
            .map(|instruction| match instruction {
                Instruction::Assert(artifact, _) | Instruction::Retract(artifact) => artifact,
            })
            .collect()
    }

    /// Seed the always-present `time` fact (every `tonk:invite` transient
    /// carries it, matched or not).
    fn time_fact(changes: &mut Changes, of: &Entity) {
        the!("dom.event/time-stamp")
            .of(of.clone())
            .is(1.0)
            .assert(changes);
    }

    #[test]
    fn it_reads_an_entity_space() {
        // A DID deserializes as `Value::Entity` (any string with a `:`) —
        // the FAB's routeless share claim asserts it this way.
        let did_value: Value = serde_json::from_str(&format!("\"{DID}\"")).unwrap();
        let did = match did_value {
            Value::Entity(entity) => entity,
            other => panic!("DID should deserialize as Entity, got {other:?}"),
        };
        let of: Entity = "did:key:zInviteCommand".parse().expect("entity");
        let mut changes = Changes::new();
        time_fact(&mut changes, &of);
        the!("xyz.tonk.invite/space")
            .of(of)
            .is(did)
            .assert(&mut changes);
        assert_eq!(
            invite_space_from_facts(&artifacts(changes)).as_deref(),
            Some(DID),
        );
    }

    #[test]
    fn it_reads_a_string_space() {
        let of: Entity = "did:key:zInviteCommand".parse().expect("entity");
        let mut changes = Changes::new();
        time_fact(&mut changes, &of);
        the!("xyz.tonk.invite/space")
            .of(of)
            .is(DID.to_string())
            .assert(&mut changes);
        assert_eq!(
            invite_space_from_facts(&artifacts(changes)).as_deref(),
            Some(DID),
        );
    }

    #[test]
    fn it_returns_none_without_a_space_fact() {
        // The shape every existing space's frozen `tonk:invite` descriptor
        // dispatches — the handler must fall back to the dispatch origin.
        let of: Entity = "did:key:zInviteCommand".parse().expect("entity");
        let mut changes = Changes::new();
        time_fact(&mut changes, &of);
        assert!(invite_space_from_facts(&artifacts(changes)).is_none());
    }

    #[test]
    fn it_treats_a_blank_space_as_none() {
        let of: Entity = "did:key:zInviteCommand".parse().expect("entity");
        let mut changes = Changes::new();
        time_fact(&mut changes, &of);
        the!("xyz.tonk.invite/space")
            .of(of)
            .is("   ".to_string())
            .assert(&mut changes);
        assert!(invite_space_from_facts(&artifacts(changes)).is_none());
    }
}

/// The pure untitled-label picker the create handler uses. Native.
#[cfg(all(test, not(all(target_arch = "wasm32", target_os = "unknown"))))]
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

/// The notebook's block sequence keeps ONE entry per block, whatever the
/// element believed when it wrote. Native, like the creation test below:
/// these exercise the library's rules through `evaluate_body`, which is the
/// same evaluator on every target; the wasm suite's `tests` module runs the
/// notebook placement tests (`it_places_and_removes_notebook_blocks`,
/// `it_moves_a_notebook_block_without_leaving_its_old_entry`) in the browser.
#[cfg(all(test, not(all(target_arch = "wasm32", target_os = "unknown"))))]
mod notebook_sequence_tests {
    use super::*;

    const NOTEBOOK: &str = include_str!("../../../tonk-core/assets/library/notebook.yaml");

    /// A retitle no provider claims: dialog alone would say nothing
    /// handled it. Run the way the palette runs it, its rule also gives
    /// the invocation the notebook it renamed as its output, so the
    /// palette says it took.
    #[dialog_common::test]
    async fn a_followed_retitle_produces_the_notebook_it_renamed() {
        let (app, state, _lsp) =
            crate::router::api_router_with_state(super::profile_library_tests::test_state().await);
        let key = create_space_inner(&state, "Followed retitle", None)
            .await
            .expect("the space creates");
        seed(&state, &key, NOTEBOOK).await;
        let repo = key.as_str();

        let post = |path: String, body: serde_json::Value| {
            let app = app.clone();
            async move {
                let response = tower::ServiceExt::oneshot(
                    app,
                    axum::http::Request::builder()
                        .uri(path)
                        .method("POST")
                        .header("content-type", "application/json")
                        .body(axum::body::Body::from(body.to_string()))
                        .unwrap(),
                )
                .await
                .unwrap();
                assert!(response.status().is_success(), "{}", response.status());
                let body = axum::body::to_bytes(response.into_body(), usize::MAX)
                    .await
                    .unwrap();
                serde_json::from_slice::<serde_json::Value>(&body).unwrap()
            }
        };
        let run = "urn:uuid:palette-retitle";
        post(
            format!("/api/repository/{key}/branch/{CONTENT_BRANCH}/transact"),
            serde_json::json!({
                "claims": [{ "op": "assert", "application": {
                    "predicate": { "kind": "transient", "concept": { "with": {
                        "subject": { "the": "xyz.tonk.notebook.retitle/subject", "as": "Entity" },
                        "title": { "the": "xyz.tonk.notebook.retitle/title", "as": "Text" },
                        "invoked-at": { "the": "xyz.tonk.command/invoked-at", "as": "Float" },
                        "invoked-concept": { "the": "xyz.tonk.command/concept", "as": "Entity" }
                    } } },
                    "parameters": {
                        "this": run,
                        "subject": "id:notebook/scratch",
                        "title": "Renamed",
                        "invoked-at": 1_700_000_000_000.0,
                        "invoked-concept": "tonk:notebook/retitle"
                    }
                } }]
            }),
        )
        .await;
        let field = |name: &str, kind: &str| {
            serde_json::json!({
                "the": format!("xyz.tonk.invocation/{name}"), "as": kind,
                "cardinality": "one", "in": "session:", "optional": true
            })
        };
        let query = serde_json::json!({
            "predicate": { "with": {
                "invoked": { "the": "xyz.tonk.invocation/invoked", "as": "Float", "cardinality": "one", "in": "session:" },
                "output": field("output", "Entity"),
                "unhandled": field("unhandled", "Boolean"),
                "failed": field("failed", "Text")
            } },
            "terms": { "this": run, "invoked": { "?": { "name": "invoked" } },
                "output": { "?": { "name": "output" } },
                "unhandled": { "?": { "name": "unhandled" } },
                "failed": { "?": { "name": "failed" } } }
        });
        let mut found = serde_json::Value::Null;
        for _ in 0..200 {
            found = post(
                format!("/api/repository/{key}/branch/{CONTENT_BRANCH}/query"),
                query.clone(),
            )
            .await;
            if found
                .get(0)
                .is_some_and(|row| !row["fields"]["unhandled"].is_null())
            {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        let named = rows(
            &state,
            repo,
            "notebook/named:\n  this: ?this\n  title: ?title\n",
        )
        .await;
        assert!(
            named
                .iter()
                .any(|row| row.get("title").and_then(|title| title.as_str()) == Some("Renamed")),
            "and it took: {named:#?}"
        );
        let fields = &found[0]["fields"];
        assert_eq!(
            fields["output"], "id:notebook/scratch",
            "its rule names the notebook: {found}"
        );
        assert_eq!(
            fields["unhandled"], true,
            "dialog still says no provider claimed it, which is why the output matters: {found}"
        );
        assert!(fields["failed"].is_null(), "{found}");
        // Read the branch's own tree, not the stack: the output is the
        // session's, and the branch holds none of it.
        let committed = {
            use futures_util::StreamExt as _;
            let tonk = state.read().await;
            let session = tonk
                .reactor
                .repository(repo)
                .branch(CONTENT_BRANCH)
                .acquire(&tonk.operator)
                .await
                .expect("the branch opens");
            let snapshot = session.handle().snapshot().expect("the branch has a head");
            let claims = snapshot
                .claims()
                .select(
                    dialog_corpus::Selector::new()
                        .the(tonk_schema::invocation::Output::the().into()),
                )
                .perform(&tonk.operator)
                .await
                .expect("the branch reads");
            futures_util::pin_mut!(claims);
            let mut count = 0;
            while let Some(claim) = claims.next().await {
                claim.expect("a claim decodes");
                count += 1;
            }
            count
        };
        assert_eq!(
            committed, 0,
            "the output stays in the session, never on the branch"
        );
    }

    /// A fresh space with the notebook library, and so its scratch
    /// notebook: blocks `1`, `2` and `3` under `N1`, `N5` and `N9`.
    async fn notebook_space(name: &str) -> (AppState, String) {
        let state = crate::router::command::tests::native::test_state().await;
        let key = create_space_inner(&state, name, None)
            .await
            .expect("the space creates");
        seed(&state, &key, NOTEBOOK).await;
        (state, key)
    }

    async fn seed(state: &AppState, repo: &str, document: &str) {
        let tonk = state.read().await;
        super::super::evaluate::evaluate_body(
            &tonk,
            repo,
            CONTENT_BRANCH,
            document.to_owned(),
            true,
        )
        .await
        .unwrap_or_else(|e| panic!("seed failed: {e}"));
    }

    async fn rows(
        state: &AppState,
        repo: &str,
        query: &str,
    ) -> Vec<std::collections::BTreeMap<String, serde_json::Value>> {
        let tonk = state.read().await;
        let response = super::super::evaluate::evaluate_body(
            &tonk,
            repo,
            CONTENT_BRANCH,
            query.to_owned(),
            false,
        )
        .await
        .unwrap_or_else(|e| panic!("query failed: {e}"));
        response
            .matches_after
            .first()
            .map(|block| {
                block
                    .results
                    .iter()
                    .map(|result| {
                        let mut fields = result.fields.clone();
                        fields.insert(
                            "this".to_owned(),
                            serde_json::Value::String(result.this.clone()),
                        );
                        fields
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    /// The scratch notebook's sequence, as `key -> block`, in key order.
    async fn scratch_entries(
        state: &AppState,
        repo: &str,
    ) -> std::collections::BTreeMap<String, String> {
        rows(
            state,
            repo,
            "notebook:\n  this: id:notebook/scratch\n  block: {?key: ?block}\n",
        )
        .await
        .first()
        .and_then(|row| row.get("block"))
        .and_then(|entries| entries.as_object())
        .map(|entries| {
            entries
                .iter()
                .filter_map(|(key, block)| Some((key.clone(), block.as_str()?.to_owned())))
                .collect()
        })
        .unwrap_or_default()
    }

    /// The keys `block` is entered under in the scratch notebook.
    fn keys_of(entries: &std::collections::BTreeMap<String, String>, block: &str) -> Vec<String> {
        entries
            .iter()
            .filter(|(_, held)| held.as_str() == block)
            .map(|(key, _)| key.clone())
            .collect()
    }

    /// A second entry for the seed's first block, written directly the
    /// way a placement that never retracted the first one left it.
    const DUPLICATE_FIRST: &str =
        "notebook/blocks!:\n  this: id:notebook/scratch\n  block: {NZ: id:notebook/scratch/1}\n";

    /// A PLACEMENT leaves the block with one entry, the placed one,
    /// whatever entries it held before.
    ///
    /// The element places a block it reads as having no entry. Reading
    /// it that way while an entry existed (the entry had not rendered
    /// yet) used to ADD the new entry beside the old one: the block sat
    /// in the sequence twice, and every later insert beside it derived
    /// its position from the wrong one.
    #[dialog_common::test]
    async fn it_places_a_block_out_of_every_entry_it_held() {
        let (state, key) = notebook_space("test-notebook-place-once").await;
        let repo = key.as_str();

        seed(
            &state,
            repo,
            "block/place!:\n  subject: id:notebook/scratch/1\n  notebook: id:notebook/scratch\n  key: \"NX\"\n",
        )
        .await;
        let entries = scratch_entries(&state, repo).await;
        assert_eq!(
            keys_of(&entries, "id:notebook/scratch/1"),
            vec!["NX".to_owned()],
            "the block holds the placed entry and no other: {entries:#?}"
        );
        assert_eq!(entries.len(), 3, "one entry per block: {entries:#?}");
    }

    /// Placing a block under the key it already holds keeps that entry:
    /// the entries a placement clears are the OTHER ones.
    #[dialog_common::test]
    async fn it_keeps_an_entry_placed_again_under_its_own_key() {
        let (state, key) = notebook_space("test-notebook-place-same").await;
        let repo = key.as_str();

        seed(
            &state,
            repo,
            "block/place!:\n  subject: id:notebook/scratch/1\n  notebook: id:notebook/scratch\n  key: \"N1\"\n",
        )
        .await;
        let entries = scratch_entries(&state, repo).await;
        assert_eq!(
            keys_of(&entries, "id:notebook/scratch/1"),
            vec!["N1".to_owned()],
            "{entries:#?}"
        );
    }

    /// A MOVE leaves the block with only its new entry, even when the
    /// `from` it names is not the only entry it held: a block entered
    /// twice is repaired by its next move rather than keeping a stray.
    #[dialog_common::test]
    async fn it_moves_a_twice_entered_block_out_of_both_entries() {
        let (state, key) = notebook_space("test-notebook-move-duplicate").await;
        let repo = key.as_str();
        seed(&state, repo, DUPLICATE_FIRST).await;
        assert_eq!(
            keys_of(
                &scratch_entries(&state, repo).await,
                "id:notebook/scratch/1"
            ),
            vec!["N1".to_owned(), "NZ".to_owned()],
            "the fixture enters the block twice"
        );

        seed(
            &state,
            repo,
            "block/move!:\n  subject: id:notebook/scratch/1\n  notebook: id:notebook/scratch\n  from: \"N1\"\n  key: \"N7\"\n",
        )
        .await;
        let entries = scratch_entries(&state, repo).await;
        assert_eq!(
            keys_of(&entries, "id:notebook/scratch/1"),
            vec!["N7".to_owned()],
            "only the new entry is left: {entries:#?}"
        );
    }

    /// A REMOVAL takes the block out of every entry it held, not just the
    /// one the element named; otherwise the stray entry brings it back.
    #[dialog_common::test]
    async fn it_removes_a_twice_entered_block_from_both_entries() {
        let (state, key) = notebook_space("test-notebook-remove-duplicate").await;
        let repo = key.as_str();
        seed(&state, repo, DUPLICATE_FIRST).await;

        seed(
            &state,
            repo,
            "block/remove!:\n  subject: id:notebook/scratch/1\n  notebook: id:notebook/scratch\n  key: \"N1\"\n",
        )
        .await;
        let entries = scratch_entries(&state, repo).await;
        assert!(
            keys_of(&entries, "id:notebook/scratch/1").is_empty(),
            "no entry is left for the removed block: {entries:#?}"
        );
        assert_eq!(entries.len(), 2, "the other blocks stay: {entries:#?}");
    }

    /// A block inserted after a twice-entered block lands after the entry
    /// the PAGE shows, which is the first one in key order.
    ///
    /// The neighbour's position used to be read under the default `last`
    /// pick, which chose the stray entry near the end of the document, so
    /// typing a paragraph after the first one placed it somewhere far below.
    #[dialog_common::test]
    async fn it_inserts_after_the_entry_the_page_shows() {
        let (state, key) = notebook_space("test-notebook-insert-after-duplicate").await;
        let repo = key.as_str();
        seed(&state, repo, DUPLICATE_FIRST).await;

        // What `insert_notation` writes for one paragraph typed between
        // the first and second blocks.
        seed(
            &state,
            repo,
            "block/insert!:\n  this: ?b0\n  notebook: id:notebook/scratch\n  source: \"Hello world\"\n  next: id:notebook/scratch/2\n  prev: id:notebook/scratch/1\n",
        )
        .await;
        let sources = rows(
            &state,
            repo,
            "notebook/block:\n  this: ?this\n  notebook: id:notebook/scratch\n  source: \"Hello world\"\n",
        )
        .await;
        let inserted = sources
            .first()
            .and_then(|row| row.get("this"))
            .and_then(|this| this.as_str())
            .map(str::to_owned)
            .expect("the inserted block exists");
        let entries = scratch_entries(&state, repo).await;
        let keys = keys_of(&entries, &inserted);
        assert_eq!(keys.len(), 1, "one entry for the new block: {entries:#?}");
        assert!(
            "N1" < keys[0].as_str() && keys[0].as_str() < "N5",
            "the new block sits between the first block's shown entry and the second block: {entries:#?}"
        );
    }
}

/// The pure library-URL selector. Native.
/// The rename result → outcome mapping. Native.
#[cfg(all(test, not(all(target_arch = "wasm32", target_os = "unknown"))))]
mod notebook_creation_tests {
    use super::*;

    const NOTEBOOK_LIBRARY: &str = include_str!("../../../tonk-core/assets/library/notebook.yaml");

    /// Notebook creation with NO worker provider: the page-built notation
    /// (the inspector element's `create_notation`, evaluated through the
    /// same pipeline its host consumer submits on) writes `notebook/named`
    /// and the draft's blocks in one commit, and the library's own rules
    /// persist the inserted blocks. This is the end-to-end guard for the
    /// retired `CreateNotebook` provider — its failure mode is the old
    /// one: creation silently doing nothing.
    #[dialog_common::test]
    async fn it_creates_a_notebook_from_the_page_built_notation_alone() {
        use futures_util::StreamExt as _;

        let state = crate::router::command::tests::native::test_state().await;
        let key = create_space_inner(&state, "Notebook Host", None)
            .await
            .expect("the space creates");
        let tonk = state.read().await;
        // The notebook library installs onto the space, rules and all —
        // what a notebook-using space carries.
        super::super::evaluate::evaluate_body(
            &tonk,
            &key,
            CONTENT_BRANCH,
            NOTEBOOK_LIBRARY.to_owned(),
            true,
        )
        .await
        .expect("the notebook library installs");

        let notation = tonk_inspector::notation::create_notation(
            "notebook:probe",
            "Groceries: a \"list\"",
            "# Groceries\n\nmilk\n\neggs",
        )
        .expect("the document builds");
        let response =
            super::super::evaluate::evaluate_body(&tonk, &key, CONTENT_BRANCH, notation, true)
                .await
                .expect("the creation evaluates");
        assert!(
            response.commits.claims > 0,
            "the creation must commit, not silently no-op"
        );

        // Read back what landed on the notebook entity and its blocks.
        let session = tonk
            .reactor
            .repository(&key)
            .branch(CONTENT_BRANCH)
            .acquire(&tonk.operator)
            .await
            .expect("the content branch opens");
        let entity: dialog_corpus::Entity = "notebook:probe".parse().unwrap();
        let stream = session
            .handle()
            .claims()
            .select(dialog_corpus::Selector::new().of(entity))
            .perform(&tonk.operator)
            .await
            .expect("the notebook claims select");
        tokio::pin!(stream);
        let mut named = None;
        let mut sequence_entries = 0usize;
        while let Some(artifact) = stream.next().await {
            let artifact = artifact
                .expect("a claim reads")
                .to_owned()
                .expect("a claim decodes");
            let attribute = artifact.the.to_string();
            if attribute == "xyz.tonk.notebook/title"
                && let dialog_corpus::Value::String(title) = &artifact.is
            {
                named = Some(title.clone());
            }
            if attribute.starts_with("xyz.tonk.notebook/") {
                sequence_entries += 1;
            }
        }
        let named = named.expect("the notebook is named");
        assert_eq!(
            named, "Groceries: a \"list\"",
            "the YAML-hostile title survives as data"
        );
        assert!(
            sequence_entries >= 3,
            "the three draft blocks land in the sequence (got {sequence_entries} notebook facts)"
        );
    }
}

#[cfg(all(test, not(all(target_arch = "wasm32", target_os = "unknown"))))]
mod rename_repository_tests {
    use super::*;
    use crate::router::command::{CommandOrigin, invoke_commands};
    use dialog_corpus::Statement;
    use dialog_query::the;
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

        let mut changes = dialog_corpus::Changes::new();
        let command: dialog_corpus::Entity = "cmd:rename".parse().unwrap();
        the!("xyz.tonk.command.rename-repository/name")
            .of(command.clone())
            .is("After Rename".to_string())
            .assert(&mut changes);
        the!("xyz.tonk.rename-repository/space")
            .of(command)
            .is(key.parse::<dialog_corpus::Entity>().unwrap())
            .assert(&mut changes);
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
            name: tonk_schema::domain::command::current::rename_repository::Name(name.into()),
            space: tonk_schema::domain::command::rename_repository::Space(space.parse().unwrap()),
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
                subject: tonk_schema::domain::command::current::remove_space::Subject(
                    target.parse().unwrap(),
                ),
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
                time: tonk_schema::domain::command::current::check_update::Time(0.0),
                space: tonk_schema::domain::command::check_update::Space(
                    "id:not-a-space".parse().unwrap(),
                ),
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
                name: tonk_schema::domain::command::current::profile_rename::Name("   ".into()),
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
                .handle()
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

#[cfg(test)]
pub(crate) mod profile_library_tests {
    use super::*;
    use dialog_query::{Query, Term};
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    use wasm_bindgen_test::wasm_bindgen_test_configure;
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    wasm_bindgen_test_configure!(run_in_service_worker);

    const CURRENT: &str = include_str!("../../../tonk-core/assets/library/profile.yaml");

    // Storybook UI-03: legacy account views migrate without resetting data.
    // Exact shipped bytes at staging 95fea7462, before the account-view stack.
    const BEFORE_ACCOUNT_VIEWS: &str =
        include_str!("../../tests/fixtures/profile-before-account-views.yaml");

    #[dialog_common::test]
    async fn profile_library_upgrades_before_account_views() {
        let tonk = test_state().await;
        install_recorded(&tonk, PROFILE_LIBRARY_URL, BEFORE_ACCOUNT_VIEWS).await;
        assert_account_views_migrate(&tonk).await;
    }

    #[dialog_common::test]
    async fn profile_library_upgrades_unrecorded_account_views() {
        let tonk = test_state().await;
        evaluate_authored(&tonk, BEFORE_ACCOUNT_VIEWS).await;
        assert_account_views_migrate(&tonk).await;
    }

    #[dialog_common::test]
    async fn profile_library_upgrades_retained_account_schemas() {
        let tonk = test_state().await;
        install_recorded(&tonk, PROFILE_LIBRARY_URL, BEFORE_ACCOUNT_VIEWS).await;
        // Unchanged definitions are absent from this installation's delta.
        // The next upgrade therefore encounters the old schemas even though
        // it successfully withdraws everything in the latest install record.
        reconcile_profile_library_from(
            &tonk,
            format!("{BEFORE_ACCOUNT_VIEWS}\n# intermediate release\n"),
        )
        .await
        .expect("intermediate release installs");
        assert_account_views_migrate(&tonk).await;
    }

    #[dialog_common::test]
    async fn profile_library_upgrades_account_views_with_unusable_provenance() {
        let tonk = test_state().await;
        install_recorded(&tonk, PROFILE_LIBRARY_URL, BEFORE_ACCOUNT_VIEWS).await;
        let session = tonk
            .reactor
            .profile_repository()
            .branch(&tonk.active_branch)
            .acquire(&tonk.operator)
            .await
            .unwrap();
        let installation = profile_library_installations(&tonk, &session)
            .await
            .unwrap()
            .pop()
            .unwrap();
        let mut broken = installation.installed.clone();
        broken.version.0 = "unavailable-legacy-version".to_owned();
        session
            .handle()
            .transaction()
            .retract(installation.installed)
            .assert(broken)
            .commit()
            .publish()
            .perform(&tonk.operator)
            .await
            .unwrap();
        assert_account_views_migrate(&tonk).await;
    }

    async fn assert_account_views_migrate(tonk: &TonkState) {
        let (profile_name, space) = install_sentinels(tonk).await;
        evaluate_authored(tonk, AUTHORED).await;
        reconcile_profile_library_from(tonk, CURRENT.to_owned())
            .await
            .expect("pre-refactor account library upgrades");
        let session = tonk
            .reactor
            .profile_repository()
            .branch(&tonk.active_branch)
            .acquire(&tonk.operator)
            .await
            .unwrap();
        assert!(
            assertions_are_current(
                tonk,
                &session,
                &prepare_profile_library(CURRENT.to_owned())
                    .await
                    .unwrap()
                    .assertions
            )
            .await
            .unwrap()
        );
        assert!(!view_snapshot(tonk).await.contains("ui-hub-account"));
        // Exercise the renderer's actual stylesheet-binding query, not just
        // the new HTML. Missing embeds leave the hub completely unstyled.
        let query = tonk_template::resolve::view_embeds_query("tonk:hub")
            .unwrap()
            .into_concept_query()
            .unwrap();
        let embeds = tonk
            .reactor
            .profile_repository()
            .branch(&tonk.active_branch)
            .query(query)
            .perform(&tonk.operator)
            .await
            .unwrap();
        let rows = serde_json::to_value(&embeds).unwrap();
        let bytes: Vec<u8> = serde_json::from_value(rows[0]["fields"]["embeds"].clone())
            .expect("the renderer receives compiled embed bytes");
        let embeds = tonk_template::embed::Embeds::decode(&bytes)
            .expect("the renderer can decode the migrated embeds");
        assert_eq!(embeds.embeds["ui@space"].entity, "tonk:space");
        assert_eq!(embeds.embeds["ui@space"].name, "ui");
        assert!(
            route_paths(tonk)
                .await
                .iter()
                .any(|path| path == "/authored-profile")
        );
        let names: Vec<tonk_schema::ProfileName> = session
            .handle()
            .query()
            .select(Query::<tonk_schema::ProfileName> {
                this: Term::from(profile_name.this.clone()),
                name: Term::var("name"),
            })
            .perform(&tonk.operator)
            .try_vec()
            .await
            .unwrap();
        assert_eq!(names, vec![profile_name]);
        let spaces: Vec<tonk_schema::Space> = session
            .handle()
            .query()
            .select(Query::<tonk_schema::Space> {
                this: Term::from(space.this.clone()),
                subject: Term::var("subject"),
                status: Term::var("status"),
            })
            .perform(&tonk.operator)
            .try_vec()
            .await
            .unwrap();
        assert_eq!(spaces, vec![space]);
        let revision = session.handle().revision();
        // Discard the worker's receipt to exercise persisted idempotence.
        let fresh = prepare_profile_library(CURRENT.to_owned()).await.unwrap();
        tonk.profile_library.receipt.lock().unwrap().clear();
        assert_eq!(
            reconcile_prepared_profile_library(tonk, fresh)
                .await
                .unwrap(),
            ProfileLibraryOutcome::Unchanged
        );
        assert_eq!(session.handle().revision(), revision);
    }

    // Reduced from rust/tonk-core/assets/library/profile.yaml at
    // eff85b2ab^ (the last revision before the account-model reland removed
    // the misleading empty-state row). Keeping only the identities involved
    // in this regression makes the ownership boundary explicit.
    const HISTORICAL: &str = r#"
concept!: &space
  this: tonk:space
  description: A space on this account.
  with:
    subject:
      description: The repository subject.
      the: xyz.tonk.space/subject
      cardinality: :one
      as: entity

view!:
  this: space
  show:
    directory: |
      <div class="stack"><div class="sempty">no spaces yet</div></div>

concept!: &route
  this: tonk:route
  description: A route from a path to a model.
  with:
    path:
      description: The path pattern.
      the: xyz.tonk.route/path
      cardinality: :one
      as: text
    concept:
      description: The model rendered for the path.
      the: xyz.tonk.route/concept
      cardinality: :one
      as: entity

route!: &obsolete-profile-library
  this: id:obsolete-profile-library
  path: "/obsolete-profile-library"
  concept: space
"#;

    const AUTHORED: &str = r#"
route!: &authored-profile-route
  this: id:authored-profile-route
  path: "/authored-profile"
  concept: space
"#;

    const FOREIGN: &str = r#"
route!: &foreign-profile-route
  this: id:foreign-profile-route
  path: "/foreign-profile"
  concept: space
"#;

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
                reactor: crate::Reactor::new(profile.credential().clone()),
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

    async fn install_recorded(tonk: &TonkState, source: &str, library: &str) {
        let seed = seed_version(library);
        super::super::evaluate::evaluate_profile_body_recording(
            tonk,
            PROFILE_BRANCH,
            library.to_owned(),
            &|minted| {
                seed_record_facts(
                    &seed,
                    source,
                    SEED_NONE,
                    SEED_NONE,
                    &encode_seed_version(minted),
                )
            },
        )
        .await
        .expect("historical library installs");
    }

    async fn evaluate_authored(tonk: &TonkState, document: &str) {
        super::super::evaluate::evaluate_profile_body_recording(
            tonk,
            PROFILE_BRANCH,
            document.to_owned(),
            &|_| Vec::new(),
        )
        .await
        .expect("authored profile document evaluates");
    }

    async fn install_sentinels(tonk: &TonkState) -> (tonk_schema::ProfileName, tonk_schema::Space) {
        let profile_name = tonk_schema::ProfileName::new(
            tonk.profile.did().this(),
            "independently authored".to_owned(),
        );
        let space = tonk_schema::Space::new(
            &tonk.profile.did(),
            tonk_schema::Replica::initialized_status(),
        );
        tonk.reactor
            .profile_repository()
            .branch(&tonk.active_branch)
            .transaction()
            .assert(profile_name.clone())
            .assert(space.clone())
            .commit()
            .perform(&tonk.operator)
            .await
            .expect("sentinel account and authored profile facts commit");
        (profile_name, space)
    }

    async fn view_snapshot(tonk: &TonkState) -> String {
        let wire = tonk_template::resolve::view_query("tonk:space").expect("view query builds");
        let query = wire
            .into_concept_query()
            .expect("view query is a concept query");
        let rows = tonk
            .reactor
            .profile_repository()
            .branch(&tonk.active_branch)
            .query(query)
            .perform(&tonk.operator)
            .await
            .expect("view query runs");
        serde_json::to_string(&rows).expect("view rows serialize")
    }

    async fn route_paths(tonk: &TonkState) -> Vec<String> {
        let session = tonk
            .reactor
            .profile_repository()
            .branch(&tonk.active_branch)
            .acquire(&tonk.operator)
            .await
            .expect("profile branch opens");
        session
            .handle()
            .query()
            .select(Query::<tonk_schema::Route> {
                this: Term::var("this"),
                path: Term::var("path"),
                concept: Term::var("concept"),
            })
            .perform(&tonk.operator)
            .try_vec()
            .await
            .expect("routes resolve")
            .into_iter()
            .map(|route| route.path.0)
            .collect()
    }

    async fn raw_values(tonk: &TonkState, the: &str, of: &str) -> Vec<dialog_corpus::Value> {
        use dialog_corpus::Selector;
        use futures_util::StreamExt as _;

        let session = tonk
            .reactor
            .profile_repository()
            .branch(&tonk.active_branch)
            .acquire(&tonk.operator)
            .await
            .expect("profile branch opens");
        let stream = session
            .handle()
            .claims()
            .select(
                Selector::new()
                    .the(the.parse().expect("attribute parses"))
                    .of(of.parse().expect("entity parses")),
            )
            .perform(&tonk.operator)
            .await
            .expect("raw claim query starts");
        tokio::pin!(stream);
        let mut values = Vec::new();
        while let Some(claim) = stream.next().await {
            values.push(
                claim
                    .expect("raw claim reads")
                    .to_owned()
                    .expect("raw claim materializes")
                    .is,
            );
        }
        values
    }

    /// The stored `show` template still carries its `with:src`.
    ///
    /// The renderer scans the stored template to learn which embeds to
    /// inject, so an attribute lost during lowering means nothing is
    /// ever resolved — no query, no injection, and no error.
    #[dialog_common::test]
    async fn a_stored_template_keeps_its_embed_attribute() {
        let tonk = test_state().await;
        install_recorded(&tonk, PROFILE_LIBRARY_URL, CURRENT).await;

        for (entity, expected) in [
            ("tonk:space", "with:src=\"ui\""),
            ("tonk:hub", "with:src=\"ui@space\""),
        ] {
            let wire = tonk_template::resolve::view_query(entity).expect("view query builds");
            let query = wire
                .into_concept_query()
                .expect("view query is a concept query");
            let rows = tonk
                .reactor
                .profile_repository()
                .branch(&tonk.active_branch)
                .query(query)
                .perform(&tonk.operator)
                .await
                .expect("view query runs");
            let rendered = serde_json::to_string(&rows).expect("rows serialize");
            assert!(
                rendered.contains("with:src"),
                "{entity}: the stored template kept its embed attribute",
            );
            let _ = expected;
        }
    }

    /// The same retrieval check for `bindings`, the field `embeds` was
    /// modelled on.
    ///
    /// If this fails too, the fallback has been silently carrying the
    /// binding path in production and the shape is wrong for both. If
    /// it passes while `embeds` fails in the browser, the difference is
    /// not the predicate shape.
    #[dialog_common::test]
    async fn a_views_compiled_bindings_are_readable_off_the_branch() {
        let tonk = test_state().await;
        install_recorded(&tonk, PROFILE_LIBRARY_URL, CURRENT).await;

        // The Hub view binds sign-out declaratively; the
        // space list's own forms all dispatch through receipt-aware
        // elements, so it carries no bindings to read.
        let wire =
            tonk_template::resolve::view_bindings_query("tonk:hub").expect("bindings query builds");
        let query = wire
            .into_concept_query()
            .expect("bindings query is a concept query");
        let rows = tonk
            .reactor
            .profile_repository()
            .branch(&tonk.active_branch)
            .query(query)
            .perform(&tonk.operator)
            .await
            .expect("bindings query runs");
        let rendered = serde_json::to_string(&rows).expect("rows serialize");
        assert!(
            !rows.is_empty(),
            "the hub view carries compiled bindings: {rendered}",
        );
    }

    /// A view's compiled embeds are readable off the branch by the
    /// query the renderer actually issues.
    ///
    /// The unit tests around this stub the query RESPONSE, so they
    /// prove the decode but never the retrieval — which is the same
    /// blind spot that let the original bug ship: a check that verified
    /// a name while the query asked a different question. This runs the
    /// real query against a real store holding the real library.
    ///
    /// `tonk:hub` is the interesting subject: it embeds
    /// `ui@space`, so the pair it stores names ANOTHER view, and a
    /// renderer that failed to read it would fall back to the bare name
    /// `space` and silently match nothing.
    #[dialog_common::test]
    async fn a_views_compiled_embeds_are_readable_off_the_branch() {
        let tonk = test_state().await;
        install_recorded(&tonk, PROFILE_LIBRARY_URL, CURRENT).await;

        let wire =
            tonk_template::resolve::view_embeds_query("tonk:hub").expect("embeds query builds");
        let query = wire
            .into_concept_query()
            .expect("embeds query is a concept query");
        let rows = tonk
            .reactor
            .profile_repository()
            .branch(&tonk.active_branch)
            .query(query)
            .perform(&tonk.operator)
            .await
            .expect("embeds query runs");
        let rendered = serde_json::to_string(&rows).expect("rows serialize");
        assert!(
            !rows.is_empty(),
            "the settings view carries compiled embeds: {rendered}",
        );
    }

    #[dialog_common::test]
    async fn profile_library_replaces_recorded_history_and_preserves_authored_content() {
        let mut tonk = test_state().await;
        install_recorded(&tonk, PROFILE_LIBRARY_URL, HISTORICAL).await;
        evaluate_authored(&tonk, AUTHORED).await;
        install_recorded(&tonk, "/library/foreign.yaml", FOREIGN).await;
        let (profile_name, space) = install_sentinels(&tonk).await;

        let before = view_snapshot(&tonk).await;
        assert!(
            before.contains("no spaces yet"),
            "historical facet resolves: {before}"
        );

        let wire = tonk_template::resolve::view_query("tonk:space").expect("view query builds");
        let query = wire
            .into_concept_query()
            .expect("view query is a concept query");
        let subscribed_session = tonk
            .reactor
            .profile_repository()
            .branch(&tonk.active_branch)
            .acquire(&tonk.operator)
            .await
            .expect("profile branch opens");
        let mut subscriber = subscribed_session.subscribe(query, None, 0);
        tonk.reactor
            .schedule_poll(std::sync::Arc::clone(&subscribed_session.state));
        tonk.reactor.run_scheduled_polls(&tonk.operator).await;
        while subscriber.try_recv().is_ok() {}

        tonk.shared_mut().profile_library = Default::default();
        let outcome = reconcile_profile_library(&tonk)
            .await
            .expect("profile library reconciles");
        assert_eq!(
            outcome,
            ProfileLibraryOutcome::Repaired {
                deferred_cleanup: false
            }
        );

        let after = view_snapshot(&tonk).await;
        assert!(
            !after.contains("no spaces yet"),
            "stale facet is gone: {after}"
        );
        assert!(
            after.contains("hub-rows"),
            "current facet resolves: {after}"
        );
        let mut delivered = Vec::new();
        while let Ok(bytes) = subscriber.try_recv() {
            delivered.extend_from_slice(&bytes);
        }
        let delivered: serde_json::Value =
            serde_json::from_slice(&delivered).expect("subscription delta is JSON");
        let asserted = serde_json::to_string(&delivered["asserted"]).unwrap();
        let retracted = serde_json::to_string(&delivered["retracted"]).unwrap();
        assert!(
            !asserted.contains("no spaces yet") && asserted.contains("hub-rows"),
            "the mounted view subscription receives the repaired facet: {delivered}"
        );
        assert!(
            retracted.contains("no spaces yet"),
            "the subscription delta withdraws the historical facet: {delivered}"
        );

        let paths = route_paths(&tonk).await;
        assert!(!paths.iter().any(|path| path == "/obsolete-profile-library"));
        assert!(paths.iter().any(|path| path == "/authored-profile"));
        assert!(paths.iter().any(|path| path == "/foreign-profile"));

        let session = tonk
            .reactor
            .profile_repository()
            .branch(&tonk.active_branch)
            .acquire(&tonk.operator)
            .await
            .expect("profile branch opens");
        let revision = session.handle().revision();
        let profile = profile_library_installations(&tonk, &session)
            .await
            .expect("profile records resolve");
        assert_eq!(profile.len(), 1, "only the current profile record remains");
        assert_eq!(
            profile[0].installed.this.to_string(),
            crate::router::library::version(CURRENT).await
        );
        let assertions = assertions_at_version(&tonk, &session, &profile[0].installed.version.0)
            .await
            .expect("the recorded install revision exists");
        assert!(!assertions.is_empty());
        assert!(
            assertions_are_current(&tonk, &session, &assertions)
                .await
                .unwrap()
        );
        let names: Vec<tonk_schema::ProfileName> = session
            .handle()
            .query()
            .select(Query::<tonk_schema::ProfileName> {
                this: Term::from(profile_name.this.clone()),
                name: Term::var("name"),
            })
            .perform(&tonk.operator)
            .try_vec()
            .await
            .expect("profile sentinel resolves");
        assert_eq!(names, vec![profile_name]);
        let spaces: Vec<tonk_schema::Space> = session
            .handle()
            .query()
            .select(Query::<tonk_schema::Space> {
                this: Term::from(space.this.clone()),
                subject: Term::var("subject"),
                status: Term::var("status"),
            })
            .perform(&tonk.operator)
            .try_vec()
            .await
            .expect("space sentinel resolves");
        assert_eq!(spaces, vec![space]);

        assert_eq!(
            reconcile_profile_library(&tonk)
                .await
                .expect("second reconciliation succeeds"),
            ProfileLibraryOutcome::Unchanged
        );
        assert_eq!(
            session.handle().revision(),
            revision,
            "a validated unchanged library does not advance profile main"
        );
    }

    #[dialog_common::test]
    async fn profile_library_repairs_a_retained_definition_missing_from_install_history() {
        let mut tonk = test_state().await;
        install_recorded(&tonk, PROFILE_LIBRARY_URL, HISTORICAL).await;
        reconcile_profile_library_from(&tonk, CURRENT.to_owned())
            .await
            .expect("current library installs");

        let session = tonk
            .reactor
            .profile_repository()
            .branch(&tonk.active_branch)
            .acquire(&tonk.operator)
            .await
            .expect("profile branch opens");
        let installation = profile_library_installations(&tonk, &session)
            .await
            .expect("profile installation resolves")
            .pop()
            .expect("current installation exists");
        let history = assertions_at_version(&tonk, &session, &installation.installed.version.0)
            .await
            .expect("installation history resolves");

        let the: dialog_corpus::Relation = "db.meta/description"
            .parse()
            .expect("description attribute parses");
        let of: dialog_corpus::Entity = "tonk:space".parse().expect("space entity parses");
        let desired = dialog_corpus::Value::String("A space on this account.".to_owned());
        assert!(
            !history
                .iter()
                .any(|claim| claim.the == the && claim.of == of && claim.is == desired),
            "the unchanged retained definition is deliberately absent from the install delta"
        );

        session
            .handle()
            .transaction()
            .retract(super::super::claim::RawClaim {
                the: the.clone(),
                of: of.clone(),
                is: desired.clone(),
                policy: dialog_corpus::Cardinality::Many,
            })
            .assert(super::super::claim::RawClaim {
                the: the.clone(),
                of: of.clone(),
                is: dialog_corpus::Value::String("stale account writer".to_owned()),
                policy: dialog_corpus::Cardinality::Many,
            })
            .commit()
            .publish()
            .perform(&tonk.operator)
            .await
            .expect("retained definition is damaged");

        tonk.shared_mut().profile_library = Default::default();
        let outcome = reconcile_profile_library(&tonk)
            .await
            .expect("damaged retained definition reconciles");
        assert!(matches!(outcome, ProfileLibraryOutcome::Repaired { .. }));
        assert_eq!(
            raw_values(&tonk, "db.meta/description", "tonk:space").await,
            vec![desired],
            "the complete desired manifest repairs definitions absent from the install delta"
        );
        let revision = session.handle().revision();
        assert_eq!(
            reconcile_profile_library(&tonk)
                .await
                .expect("repaired library settles"),
            ProfileLibraryOutcome::Unchanged
        );
        assert_eq!(session.handle().revision(), revision);
    }

    #[dialog_common::test]
    async fn profile_library_removes_competing_values_from_owned_singletons() {
        for stale_first in [false, true] {
            let tonk = test_state().await;
            reconcile_profile_library_from(&tonk, CURRENT.to_owned())
                .await
                .expect("profile library installs");
            let expected = prepare_profile_library(CURRENT.to_owned())
                .await
                .expect("profile library prepares")
                .assertions
                .into_iter()
                .find(|claim| {
                    claim.policy.elects()
                        && claim.of.to_string() == "tonk:space"
                        && claim.the.to_string() == "xyz.tonk.view/directory"
                })
                .expect("directory facet is an owned singleton");
            let stale = super::super::claim::RawClaim {
                the: expected.the.clone(),
                of: expected.of.clone(),
                is: dialog_corpus::Value::String(
                    "<div data-stale-profile-library></div>".to_owned(),
                ),
                policy: dialog_corpus::Cardinality::Many,
            };
            let session = tonk
                .reactor
                .profile_repository()
                .branch(&tonk.active_branch)
                .acquire(&tonk.operator)
                .await
                .expect("profile branch opens");
            let mut txn = session.handle().transaction();
            if stale_first {
                txn = txn.retract(expected.clone()).assert(stale.clone()).assert(
                    super::super::claim::RawClaim {
                        policy: dialog_corpus::Cardinality::Many,
                        ..expected.clone()
                    },
                );
            } else {
                txn = txn.assert(stale.clone());
            }
            txn.commit()
                .publish()
                .perform(&tonk.operator)
                .await
                .expect("competing singleton values commit");
            let before =
                raw_values(&tonk, &expected.the.to_string(), &expected.of.to_string()).await;
            assert_eq!(before.len(), 2, "both values stand before repair");

            assert!(matches!(
                reconcile_profile_library_from(&tonk, CURRENT.to_owned())
                    .await
                    .expect("competing value repairs"),
                ProfileLibraryOutcome::Repaired { .. }
            ));
            assert_eq!(
                raw_values(&tonk, &expected.the.to_string(), &expected.of.to_string(),).await,
                vec![expected.is.clone()],
                "repair leaves the exact desired singleton for stale_first={stale_first}"
            );
            assert!(
                !view_snapshot(&tonk)
                    .await
                    .contains("data-stale-profile-library"),
                "resolved rendering uses the desired directory facet"
            );
        }
    }

    #[dialog_common::test]
    async fn profile_library_acquires_once_and_revalidates_profile_only_changes() {
        let tonk = test_state().await;
        assert_eq!(tonk.profile_library.acquisition_count(), 0);
        let (first, concurrent) = futures_util::join!(
            reconcile_profile_library(&tonk),
            reconcile_profile_library(&tonk)
        );
        first.expect("first acquisition reconciles");
        concurrent.expect("concurrent acquisition coalesces");
        assert_eq!(tonk.profile_library.acquisition_count(), 1);

        let session = tonk
            .reactor
            .profile_repository()
            .branch(&tonk.active_branch)
            .acquire(&tonk.operator)
            .await
            .expect("profile branch opens");
        session
            .handle()
            .transaction()
            .assert(tonk_schema::ProfileName::new(
                tonk.profile.did().this(),
                "profile-only change".to_owned(),
            ))
            .commit()
            .publish()
            .perform(&tonk.operator)
            .await
            .expect("profile-only change commits");
        assert_eq!(
            reconcile_profile_library(&tonk)
                .await
                .expect("profile-only change revalidates"),
            ProfileLibraryOutcome::Unchanged
        );
        assert_eq!(
            tonk.profile_library.acquisition_count(),
            1,
            "profile revision changes reuse the prepared worker input"
        );

        let mut switched = test_state().await;
        switched.shared_mut().profile_library = tonk.profile_library.clone();
        reconcile_profile_library(&switched)
            .await
            .expect("a switched profile uses the running worker input");
        assert_eq!(
            switched.profile_library.acquisition_count(),
            1,
            "profile switching does not reacquire the generation asset"
        );
    }

    #[dialog_common::test]
    async fn profile_library_development_input_replaces_the_worker_cache_atomically() {
        let tonk = test_state().await;
        reconcile_profile_library(&tonk)
            .await
            .expect("shipped profile library installs");
        let historical = tonk
            .profile_library
            .replace_input(&tonk, HISTORICAL.to_owned())
            .await
            .expect("development input prepares");
        reconcile_prepared_profile_library(&tonk, historical)
            .await
            .expect("development input reconciles");
        assert!(view_snapshot(&tonk).await.contains("no spaces yet"));
        assert_eq!(tonk.profile_library.acquisition_count(), 1);

        assert!(
            tonk.profile_library
                .replace_input(&tonk, "concept!: [".to_owned())
                .await
                .is_err(),
            "malformed development input is rejected"
        );
        let session = tonk
            .reactor
            .profile_repository()
            .branch(&tonk.active_branch)
            .acquire(&tonk.operator)
            .await
            .expect("profile branch opens");
        session
            .handle()
            .transaction()
            .assert(tonk_schema::ProfileName::new(
                tonk.profile.did().this(),
                "invalidate receipt".to_owned(),
            ))
            .commit()
            .publish()
            .perform(&tonk.operator)
            .await
            .expect("profile revision advances");
        assert_eq!(
            reconcile_profile_library(&tonk)
                .await
                .expect("cached development input revalidates"),
            ProfileLibraryOutcome::Unchanged
        );
        assert!(
            view_snapshot(&tonk).await.contains("no spaces yet"),
            "a failed update cannot expose the previously cached shipped input"
        );
        assert_eq!(tonk.profile_library.acquisition_count(), 1);
    }

    #[dialog_common::test]
    async fn profile_library_retries_a_failed_initial_acquisition() {
        let tonk = test_state().await;
        reconcile_profile_library_from(&tonk, CURRENT.to_owned())
            .await
            .expect("existing library state installs independently of acquisition cache");
        let session = tonk
            .reactor
            .profile_repository()
            .branch(&tonk.active_branch)
            .acquire(&tonk.operator)
            .await
            .expect("profile branch opens");
        let revision_before = session.handle().revision();

        tonk.profile_library.fail_next_acquisition();
        assert!(
            reconcile_profile_library(&tonk).await.is_err(),
            "the injected acquisition failure reaches the production wrapper"
        );
        assert_eq!(session.handle().revision(), revision_before);
        assert_eq!(tonk.profile_library.acquisition_count(), 1);

        assert_eq!(
            reconcile_profile_library(&tonk)
                .await
                .expect("the next sweep retries acquisition"),
            ProfileLibraryOutcome::Unchanged
        );
        assert_eq!(session.handle().revision(), revision_before);
        assert_eq!(tonk.profile_library.acquisition_count(), 2);
    }

    #[dialog_common::test]
    async fn profile_library_repairs_known_legacy_fields_without_claiming_full_cleanup() {
        let tonk = test_state().await;
        evaluate_authored(&tonk, HISTORICAL).await;

        assert!(view_snapshot(&tonk).await.contains("no spaces yet"));
        assert_eq!(
            reconcile_profile_library_from(&tonk, CURRENT.to_owned())
                .await
                .expect("legacy profile library repairs"),
            ProfileLibraryOutcome::Repaired {
                deferred_cleanup: true
            }
        );
        assert!(!view_snapshot(&tonk).await.contains("no spaces yet"));
        assert!(
            route_paths(&tonk)
                .await
                .iter()
                .any(|path| path == "/obsolete-profile-library"),
            "an unattributed legacy route is preserved for deferred cleanup"
        );
    }

    #[dialog_common::test]
    async fn profile_library_rejects_malformed_replacements_without_disturbing_the_old_install() {
        let tonk = test_state().await;
        install_recorded(&tonk, PROFILE_LIBRARY_URL, HISTORICAL).await;
        let session = tonk
            .reactor
            .profile_repository()
            .branch(&tonk.active_branch)
            .acquire(&tonk.operator)
            .await
            .expect("profile branch opens");
        let revision = session.handle().revision();

        assert!(
            reconcile_profile_library_from(&tonk, "concept!: [".to_owned())
                .await
                .is_err(),
            "malformed replacement input is rejected"
        );
        assert_eq!(session.handle().revision(), revision);
        assert!(view_snapshot(&tonk).await.contains("no spaces yet"));
        assert!(
            route_paths(&tonk)
                .await
                .iter()
                .any(|path| path == "/obsolete-profile-library"),
            "the complete old install remains visible after a parse failure"
        );
    }
}

/// wasm32-only — `evaluate_body` and the worker test `TonkState` are
/// built from the service-worker harness.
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
    use crate::router::evaluate::evaluate_body;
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

    /// The scaffold notation, embedded at compile time.
    const CORE: &str = include_str!("../../../tonk-core/assets/library/core.yaml");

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

    /// The profile bootstrap installs the library once. A boot whose
    /// shipped library matches the recorded install writes nothing: the
    /// branch head does not move. A boot whose library changed upgrades
    /// in one commit, withdrawing what the recorded install asserted and
    /// recording the new one. Before this, every boot re-evaluated the
    /// library and recorded the commit doing so, a new fact each time on
    /// a commit carrying most of the tree, which after sign-in every
    /// worker restart pushed into the account.
    ///
    /// A branch the profile moves onto (signed out onto, or added for
    /// another account) starts empty and gets its own copy of the
    /// library. The reconciliation used to evaluate onto `main` whatever
    /// branch was active, so every other branch rendered nothing: the
    /// hub showed a display's fallback instead of its view.
    #[dialog_common::test]
    async fn it_seeds_the_library_on_the_branch_that_is_active() {
        use dialog_query::{Output as _, Query, Term};

        let (_app, state, _key) = fresh_repo("test-seed-active-branch").await;
        let library = include_str!("../../../tonk-core/assets/library/profile.yaml").to_owned();
        {
            let tonk = state.read().await;
            super::reconcile_profile_library_from(&tonk, library.clone())
                .await
                .expect("main is seeded on first boot");
        }
        state.write().await.active_branch = "main-2".to_owned();
        let tonk = state.read().await;
        super::reconcile_profile_library_from(&tonk, library)
            .await
            .expect("the fresh branch is seeded too");

        let session = tonk
            .reactor
            .profile_repository()
            .branch("main-2")
            .acquire(&tonk.operator)
            .await
            .expect("acquire the fresh branch");
        assert!(
            super::read_installed_seed(&tonk, &session)
                .await
                .expect("read the seed record")
                .is_some(),
            "the fresh branch records its own install",
        );
        let routes: Vec<tonk_schema::Route> = session
            .handle()
            .query()
            .select(Query::<tonk_schema::Route> {
                this: Term::var("this"),
                path: Term::var("path"),
                concept: Term::var("concept"),
            })
            .perform(&tonk.operator)
            .try_vec()
            .await
            .expect("route query");
        assert!(
            routes.iter().any(|route| route.path.0 == "/settings"),
            "the fresh branch carries the library's routes",
        );
    }

    /// Drives `reconcile_profile_library_from` directly: `bootstrap_profile`
    /// fetches the library over the network, which the harness (no
    /// service-worker registration) cannot serve.
    #[dialog_common::test]
    async fn it_installs_the_profile_library_once_and_upgrades_it() {
        use dialog_query::{Output as _, Query, Term};

        let (_app, state, _key) = fresh_repo("test-seed-once").await;
        let tonk = state.read().await;

        let library = include_str!("../../../tonk-core/assets/library/profile.yaml");
        let first = format!(
            "{library}\nroute!: &probe/kept\n  this: id:probe/kept\n  path: \"/probe/kept\"\n  concept: tonk:settings\n\nroute!: &probe/dropped\n  this: id:probe/dropped\n  path: \"/probe/dropped\"\n  concept: tonk:settings\n"
        );
        let second = format!(
            "{library}\nroute!: &probe/kept\n  this: id:probe/kept\n  path: \"/probe/kept\"\n  concept: tonk:settings\n"
        );

        let session = tonk
            .reactor
            .profile_repository()
            .branch(&tonk.active_branch)
            .acquire(&tonk.operator)
            .await
            .expect("acquire the profile branch");
        let head = || {
            session
                .handle()
                .revision()
                .expect("the profile branch has a head")
                .version()
        };
        let installed = || async {
            super::read_installed_seed(&tonk, &session)
                .await
                .expect("read the seed record")
        };
        let paths = || async {
            let routes: Vec<tonk_schema::Route> = session
                .handle()
                .query()
                .select(Query::<tonk_schema::Route> {
                    this: Term::var("this"),
                    path: Term::var("path"),
                    concept: Term::var("concept"),
                })
                .perform(&tonk.operator)
                .try_vec()
                .await
                .expect("route query");
            routes
                .into_iter()
                .map(|route| route.path.0)
                .collect::<Vec<String>>()
        };

        super::reconcile_profile_library_from(&tonk, first.clone())
            .await
            .expect("the first boot installs the library");
        let record = installed()
            .await
            .expect("the first boot records its install");
        let first_version = crate::router::library::version(&first).await;
        assert_eq!(record.seed.to_string(), first_version);
        let seeded = head();

        super::reconcile_profile_library_from(&tonk, first.clone())
            .await
            .expect("a matching boot succeeds");
        assert_eq!(
            head(),
            seeded,
            "a boot whose library matches the recorded install must not commit"
        );
        assert_eq!(
            installed().await.expect("the record survives").version,
            record.version,
            "a matching boot leaves the install record alone"
        );

        super::reconcile_profile_library_from(&tonk, second.clone())
            .await
            .expect("a changed library upgrades");
        assert_ne!(head(), seeded, "an upgrade commits");
        let upgraded = installed().await.expect("the upgrade records itself");
        assert_eq!(
            upgraded.seed.to_string(),
            crate::router::library::version(&second).await
        );
        let running: Vec<tonk_schema::SeedInstalled> = session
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
            .expect("installed query");
        assert_eq!(
            running.len(),
            1,
            "an upgrade withdraws the earlier install record: {running:?}"
        );
        assert_eq!(
            running[0].prior.0.to_string(),
            first_version,
            "the upgrade records what it replaced"
        );
        let paths = paths().await;
        assert!(
            paths.iter().any(|path| path == "/probe/kept"),
            "a definition both libraries carry survives the upgrade: {paths:?}"
        );
        assert!(
            !paths.iter().any(|path| path == "/probe/dropped"),
            "a definition only the earlier library had is withdrawn: {paths:?}"
        );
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

    /// Build a one-entity transient `ProfileRename{this, name, marker}`
    /// batch — the facts the identity chip's `<inline-editable>` commit
    /// asserts. Mirrors how `command::tests::ping_transient` hand-builds a
    /// command transient via `the!`, carrying both the `name`
    /// (`current-target/value`) and the `marker`
    /// (`current-target.dataset/rename`) so it decodes as a `ProfileRename`.
    fn profile_rename_transient(of: &str, name: &str) -> dialog_corpus::Changes {
        use dialog_corpus::{Entity, Statement};
        use dialog_query::the;

        let entity: Entity = of.parse().expect("entity URI");
        let mut changes = dialog_corpus::Changes::new();
        the!("dom.event.current-target/value")
            .of(entity.clone())
            .is(name.to_string())
            .assert(&mut changes);
        the!("dom.event.current-target.dataset/rename")
            .of(entity)
            .is("tonk:profile".parse::<Entity>().expect("marker URI"))
            .assert(&mut changes);
        changes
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
        let changes = profile_rename_transient("did:key:zRenameCmd", "brave-lynx");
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
        let changes = profile_rename_transient("did:key:zRenameAll", "brave-lynx");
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
        let changes = profile_rename_transient("did:key:zRenameChip", "brave-lynx");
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
            .handle()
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
        let changes = profile_rename_transient("did:key:zRenameEmpty", "   ");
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

    /// Seed a notation document into the repo's `main` branch.
    async fn seed(state: &AppState, repo: &str, document: &str) {
        let guard = state.read().await;
        evaluate_body(&guard, repo, "main", document.to_owned(), true)
            .await
            .unwrap_or_else(|e| panic!("seed failed: {e}"));
    }

    /// Run a query document and return the number of result rows in
    /// its single match block (zero if the query matched nothing).
    async fn count(state: &AppState, repo: &str, query: &str) -> usize {
        let guard = state.read().await;
        let response = evaluate_body(&guard, repo, "main", query.to_owned(), false)
            .await
            .unwrap_or_else(|e| panic!("query failed: {e}"));
        response
            .matches_after
            .first()
            .map(|block| block.results.len())
            .unwrap_or(0)
    }

    /// Entries the first result row folds together under `field` — an
    /// open collection query returns ONE row per entity, its entries
    /// keyed inside the field's dictionary.
    async fn entry_count(state: &AppState, repo: &str, query: &str, field: &str) -> usize {
        rows(state, repo, query)
            .await
            .first()
            .and_then(|row| row.get(field))
            .and_then(|value| value.as_object())
            .map(|entries| entries.len())
            .unwrap_or(0)
    }

    /// Run a query document and return its result rows, as JSON.
    async fn rows(
        state: &AppState,
        repo: &str,
        query: &str,
    ) -> Vec<std::collections::BTreeMap<String, serde_json::Value>> {
        let guard = state.read().await;
        let response = evaluate_body(&guard, repo, "main", query.to_owned(), false)
            .await
            .unwrap_or_else(|e| panic!("query failed: {e}"));
        response
            .matches_after
            .first()
            .map(|block| {
                block
                    .results
                    .iter()
                    .map(|result| {
                        // `this` is the match's entity, carried beside the
                        // bound fields rather than among them.
                        let mut fields = result.fields.clone();
                        fields.insert(
                            "this".to_owned(),
                            serde_json::Value::String(result.this.clone()),
                        );
                        fields
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    /// The FAB space-rename must PERSIST. The repository banner writes a
    /// transient `tonk/rename-repository` command (its `subject` is the repo's
    /// own DID, `name` the typed value); the standard-library rule fires on
    /// commit and asserts the durable `tonk/repository` name
    /// (`xyz.tonk.repo/name`, keyed by the subject DID) on the content branch.
    /// The banner then reads that fact back, so a refresh keeps the new name
    /// rather than reverting.
    ///
    /// Regression guard: the rename flows entirely through the standard
    /// library on the content branch, but the branch query that drives the
    /// rule's fixpoint also carries dialog's auto-injected session/replica
    /// facts. A drift in those injected names breaks the rule's evaluation
    /// context, so the command commits nothing and the name silently reverts —
    /// exactly the FAB "rename dropped on refresh" symptom.
    const NOTEBOOK: &str = include_str!("../../../tonk-core/assets/library/notebook.yaml");

    /// The notebook library on a core-seeded branch: the `block`
    /// sequence seeds three entries, a `block/place` command adds a
    /// fourth under the position the element derived, and
    /// `block/remove` takes it back out.
    #[dialog_common::test]
    async fn it_places_and_removes_notebook_blocks() {
        let (_app, state, key) = fresh_repo("test-notebook-sequence").await;
        let repo = key.as_str();
        seed(&state, repo, CORE).await;
        seed(&state, repo, NOTEBOOK).await;

        let entries = "notebook:\n  this: id:notebook/scratch\n  block: {?key: ?block}\n";
        assert_eq!(
            entry_count(&state, repo, entries, "block").await,
            3,
            "the seed places three blocks"
        );

        seed(
            &state,
            repo,
            "block/place!:\n  subject: id:notebook/scratch/4\n  notebook: id:notebook/scratch\n  key: \"N7\"\n",
        )
        .await;
        assert_eq!(
            entry_count(&state, repo, entries, "block").await,
            4,
            "a placement adds an entry under its key"
        );
        assert_eq!(
            count(
                &state,
                repo,
                "notebook:\n  this: id:notebook/scratch\n  block: {N7: ?block}\n"
            )
            .await,
            1,
            "the entry is readable under the literal key"
        );

        seed(
            &state,
            repo,
            "block/remove!:\n  subject: id:notebook/scratch/4\n  notebook: id:notebook/scratch\n  key: \"N7\"\n",
        )
        .await;
        assert_eq!(
            entry_count(&state, repo, entries, "block").await,
            3,
            "a removal retracts the entry"
        );
    }

    /// A MOVE re-keys a block: its old entry goes, one under the new key
    /// takes its place, and the block itself stays. A placement alone left
    /// the old entry behind, so the block sat in the sequence twice and the
    /// earlier key put it back where it had been moved from.
    #[dialog_common::test]
    async fn it_moves_a_notebook_block_without_leaving_its_old_entry() {
        let (_app, state, key) = fresh_repo("test-notebook-move").await;
        let repo = key.as_str();
        seed(&state, repo, CORE).await;
        seed(&state, repo, NOTEBOOK).await;

        seed(
            &state,
            repo,
            "block/move!:\n  subject: id:notebook/scratch/1\n  notebook: id:notebook/scratch\n  from: \"N1\"\n  key: \"N7\"\n",
        )
        .await;
        let entries = "notebook:\n  this: id:notebook/scratch\n  block: {?key: ?block}\n";
        assert_eq!(
            entry_count(&state, repo, entries, "block").await,
            3,
            "still one entry per block"
        );
        assert_eq!(
            count(
                &state,
                repo,
                "notebook:\n  this: id:notebook/scratch\n  block: {N1: ?block}\n"
            )
            .await,
            0,
            "the old entry is gone"
        );
        assert_eq!(
            rows(
                &state,
                repo,
                "notebook:\n  this: id:notebook/scratch\n  block: {N7: ?block}\n"
            )
            .await
            .first()
            .and_then(|row| row.get("block"))
            .and_then(|entries| entries.get("N7"))
            .and_then(|block| block.as_str())
            .map(str::to_owned),
            Some("id:notebook/scratch/1".to_owned()),
            "the block is under its new key"
        );
        assert_eq!(
            count(
                &state,
                repo,
                "notebook/block:\n  this: id:notebook/scratch/1\n  notebook: ?notebook\n  source: ?source\n"
            )
            .await,
            1,
            "the block itself is untouched"
        );
    }

    /// A RUN of blocks inserted in ONE transaction lands in document order.
    ///
    /// This is the case a per-block command cannot express: block 2's
    /// position depends on block 3's, which does not exist until the same
    /// commit derives it. The chain (`next`) plus the recursive position
    /// rules resolve the whole run in a single round; a design that derived
    /// each block from its PREDECESSOR needed the predecessor's position to
    /// survive into a second round, which a transient command does not.
    #[dialog_common::test]
    async fn it_inserts_a_run_of_blocks_in_document_order() {
        let (_app, state, key) = fresh_repo("test-notebook-insert-run").await;
        let repo = key.as_str();
        seed(&state, repo, CORE).await;
        seed(&state, repo, NOTEBOOK).await;

        // Exactly what `insert_notation` emits for three blocks appended
        // after the seed's last block: written back to front, chained
        // forward by variable, every one anchored on the block the run
        // follows.
        seed(
            &state,
            repo,
            r#"block/insert!:
  this: ?b2
  notebook: id:notebook/scratch
  source: |-
    three
  next: case:none
  prev: id:notebook/scratch/3

block/insert!:
  this: ?b1
  notebook: id:notebook/scratch
  source: |-
    two
  next: ?b2
  prev: id:notebook/scratch/3

block/insert!:
  this: ?b0
  notebook: id:notebook/scratch
  source: |-
    one
  next: ?b1
  prev: id:notebook/scratch/3
"#,
        )
        .await;

        let blocks = count(
            &state,
            repo,
            "notebook/block:\n  this: ?this\n  notebook: id:notebook/scratch\n  source: ?source\n",
        )
        .await;
        let chains = count(&state, repo, "block/chain:\n  this: ?this\n  next: ?next\n").await;
        let positions = count(&state, repo, "block/position:\n  this: ?this\n  at: ?at\n").await;

        // An open collection query folds per entity: ONE row for the
        // notebook, its entries under `block` keyed by position. Order
        // lives in the KEYS: positions are fractional indices, ordered
        // lexicographically.
        let placed = rows(
            &state,
            repo,
            "notebook:\n  this: id:notebook/scratch\n  block: {?block/key: ?block}\n",
        )
        .await;
        let entry_map = placed
            .first()
            .and_then(|row| row.get("block"))
            .and_then(|v| v.as_object())
            .cloned()
            .unwrap_or_default();
        assert_eq!(
            entry_map.len(),
            6,
            "three seeded blocks plus the three inserted ones \
             (blocks={blocks} chains={chains} positions={positions} placed={placed:#?})"
        );
        let sources = rows(
            &state,
            repo,
            "notebook/block:\n  this: ?this\n  notebook: id:notebook/scratch\n  source: ?source\n",
        )
        .await;
        let source_of: std::collections::BTreeMap<String, String> = sources
            .iter()
            .filter_map(|row| {
                Some((
                    row.get("this")?.as_str()?.to_owned(),
                    row.get("source")?.as_str()?.to_owned(),
                ))
            })
            .collect();

        // Position keys are fractional indices: their LEXICOGRAPHIC
        // order is the document order, which `serde_json`'s BTreeMap
        // iteration yields directly.
        let document: Vec<&str> = entry_map
            .values()
            .filter_map(|block| source_of.get(block.as_str()?))
            .map(String::as_str)
            .collect();

        assert_eq!(
            document.len(),
            6,
            "every placed block resolves to a source: placed={placed:#?}"
        );
        assert_eq!(
            &document[3..],
            &["one", "two", "three"],
            "the run reads in document order, after the seeded blocks: {document:#?}"
        );
    }

    /// A rename must not also CREATE. Both commands are transient and both
    /// carry a title, so they decode from the same event unless their
    /// attributes differ.
    #[dialog_common::test]
    async fn it_does_not_create_a_notebook_when_retitling() {
        let (_app, state, key) = fresh_repo("test-notebook-retitle-only").await;
        let repo = key.as_str();
        seed(&state, repo, CORE).await;
        seed(&state, repo, NOTEBOOK).await;

        let before = count(
            &state,
            repo,
            "notebook/named:\n  this: ?this\n  title: ?title\n",
        )
        .await;

        seed(
            &state,
            repo,
            "notebook/retitle!:\n  subject: id:notebook/scratch\n  title: \"Renamed\"\n",
        )
        .await;

        let named = rows(
            &state,
            repo,
            "notebook/named:\n  this: ?this\n  title: ?title\n",
        )
        .await;
        assert_eq!(
            named.len(),
            before,
            "a rename renames in place, it does not add one: {named:#?}"
        );
        let titles: Vec<&str> = named
            .iter()
            .filter_map(|row| row.get("title")?.as_str())
            .collect();
        assert!(titles.contains(&"Renamed"), "and it took: {named:#?}");
    }

    #[dialog_common::test]
    async fn it_persists_a_space_rename() {
        use dialog_repository::RepositoryExt as _;

        let (_app, state, key) = fresh_repo("test-space-rename").await;
        let repo = key.as_str();
        seed(&state, repo, CORE).await;

        // Fire the FAB's rename command: a transient `tonk/rename-repository`
        // whose `subject` is the repository's own DID (the banner stamps it
        // from `data-subject`) and whose `name` is the new value. Evaluating
        // with `transact=true` commits it, which fires the library rule.
        let rename =
            format!("tonk/rename-repository!:\n  subject: {key}\n  name: \"brave-lynx\"\n");
        seed(&state, repo, &rename).await;

        // Read the name back exactly as the Hub/banner does — through
        // `repository_label`, which queries `tonk/repository` on the content
        // branch keyed by the subject DID.
        let label = {
            let tonk = state.read().await;
            let repository: dialog_repository::Repository = tonk
                .profile
                .space(repo)
                .load()
                .perform(&tonk.operator)
                .await
                .expect("repo loads");
            super::repository_label(&tonk, &repository, repo).await
        };

        assert_eq!(
            label, "brave-lynx",
            "a space rename persists to xyz.tonk.repo/name; got {label:?}",
        );
    }

    /// The lean scaffold (core alone) carries the blank canvas concept,
    /// not the sheets workspace. The blank model resolves to exactly one
    /// instance — the repo's own subject — which the blank-canvas view
    /// binds to render the lean, no-template default.
    #[dialog_common::test]
    async fn it_seeds_blank_scaffold() {
        let (_app, state, repo) = fresh_repo("test-seed-blank-scaffold").await;
        let repo = repo.as_str();
        seed(&state, repo, CORE).await;

        // The lean scaffold carries the blank canvas concept, not the
        // sheets workspace. `blank:` resolves to the repo subject (its
        // sole `dialog.replica/subject`-derived attribute); a
        // `workspace/sheet:` query would fault on an unresolved concept.
        assert_eq!(
            count(&state, repo, "blank:\n").await,
            1,
            "blank scaffold resolves the blank model to the repo subject",
        );
        assert_eq!(
            count(&state, repo, "share/blocked:\n").await,
            0,
            "local-only fallback model is seeded before a refusal exists",
        );
    }

    /// Empty spaces leave tool connection creation to the host-owned FABB.
    /// The handoff response still has its own view for explicit invitations.
    #[dialog_common::test]
    fn it_keeps_agent_handoffs_out_of_the_blank_canvas() {
        let blank_view = CORE
            .split_once("view!:\n  this: tonk:blank")
            .expect("blank view")
            .1
            .split_once("\n# The Enable-sync command")
            .expect("end of blank view")
            .0;
        assert!(
            !blank_view.contains("page-mount") && !blank_view.contains("tonk:agent-invite"),
            "opening an empty space must not mint or render a tool invitation",
        );
        assert!(
            CORE.contains("this: tonk:agent-handoff-state")
                && CORE.contains("<p data-agent-handoff-status>{status}</p>"),
            "explicit tool invitations should keep their independent response view",
        );
    }

    /// Regression guard for the dialog-injected replica identity fact the
    /// standard library queries. Dialog materializes this device's replica
    /// identity under the reserved `dialog.` namespace, and the blank canvas
    /// resolves its `subject` from `dialog.replica/subject`. When dialog
    /// renamed that attribute from `dialog.origin/subject` to
    /// `dialog.replica/subject`, a stale name in the library silently unbound
    /// the field: `blank:` resolved zero rows instead of one, so the space's
    /// content rendered an empty "Concept mismatch: subject: _" instead of the
    /// canvas.
    ///
    /// `it_seeds_blank_scaffold` above already asserts the count is 1; this
    /// test pins the *reason* — the attribute name must track what dialog
    /// injects — so a future dialog rename fails here with a clear message
    /// rather than as a blank space in the browser. This is the exact failure
    /// mode a native `cargo test` cannot catch: the fact exists only on a real
    /// branch, materialized by the reactor, which only runs on wasm.
    #[dialog_common::test]
    async fn it_binds_the_dialog_injected_replica_subject() {
        let (_app, state, repo) = fresh_repo("test-replica-subject-binds").await;
        let repo = repo.as_str();
        seed(&state, repo, CORE).await;

        // `blank:` resolves `tonk:blank`, whose sole `with` field
        // (`subject`) reads `dialog.replica/subject`. A zero means that
        // attribute name drifted from what dialog injects for the replica.
        assert_eq!(
            count(&state, repo, "blank:\n").await,
            1,
            "blank resolves its subject via dialog.replica/subject",
        );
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
        seed(&state, repo, CORE).await;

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
    /// mints an empty overlay, so a tab's `tonk:site` stamp vanished the
    /// moment the share flow wired a remote and the space view sat on its
    /// placeholder dot indefinitely.
    #[dialog_common::test]
    async fn it_keeps_subscriptions_and_overlay_when_refreshing_a_branch() {
        use std::sync::Arc;

        use dialog_query::{ConceptQuery, Query};
        use tonk_schema::meta::{Name, name::Referent};

        let (app, state, repo) = fresh_repo("test-attach-keeps-subscriptions").await;
        let repo = repo.as_str();
        seed(&state, repo, CORE).await;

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

        // An ephemeral session fact — the kind a tab's `tonk:site` stamp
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

    /// Build a one-entity transient `Invite{this, time, marker}` batch —
    /// the facts the share form's submit event asserts. Carries both the
    /// `time-stamp` (`dom.event/time-stamp`) and the `marker`
    /// (`dom.event.current-target.dataset/invite`) so it decodes as an
    /// `Invite` command and not a `PauseSync` (identical `{this, time}`
    /// shape otherwise).
    fn invite_transient(of: &str) -> dialog_corpus::Changes {
        use dialog_corpus::{Entity, Statement};
        use dialog_query::the;

        let entity: Entity = of.parse().expect("entity URI");
        let mut changes = dialog_corpus::Changes::new();
        the!("dom.event/time-stamp")
            .of(entity.clone())
            .is(1.0_f64)
            .assert(&mut changes);
        the!("dom.event.current-target.dataset/invite")
            .of(entity)
            .is("tonk:invite".parse::<Entity>().expect("marker URI"))
            .assert(&mut changes);
        changes
    }

    /// Build the routeless invite command emitted by `<tonk-share>`.
    ///
    /// Unlike a space-authored invite form, the FABB dispatches from the
    /// profile branch and names the target space explicitly. Joined members
    /// exercise this path too, so a regression here otherwise presents only
    /// as the share control waiting until its clipboard timeout.
    fn fabb_invite_transient(of: &str, subject: &dialog_varsig::Did) -> dialog_corpus::Changes {
        use dialog_corpus::Statement;
        use dialog_query::the;
        use tonk_schema::prelude::DidExt as _;

        let mut changes = invite_transient(of);
        let entity = of.parse().expect("entity URI");
        the!("xyz.tonk.invite/space")
            .of(entity)
            .is(subject.this())
            .assert(&mut changes);
        changes
    }

    /// A member who arrived through an invite can mint the next invite from
    /// the FABB. The visible failure is a timeout, but the boundary that must
    /// answer is the routeless `tonk:invite` dispatch: it has to resolve the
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
            fabb_invite_transient("did:key:zJoinedMemberFabbInvite", &subject),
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

    /// Dispatching a `tonk:invite` command clears the overlay (to rotate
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
        let changes = invite_transient("did:key:zInviteCmd");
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
            .handle()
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

    /// Drive `run_invite` with a fixed timestamp, the way a `tonk:invite`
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
            .handle()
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
            .handle()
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
    /// `space/enable-sync` command in `core.yaml` shares `CreateSpace`'s trigger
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
    /// already confirmed. `tonk:account/active` carries both or neither:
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

    /// Build the `tonk:enable-sync` transient the FAB dispatches and run it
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
        use dialog_corpus::{Changes, Statement};
        use dialog_query::{Entity, the};

        let of: Entity = "tonk:enable-sync-test".parse().expect("entity URI");
        let mut changes = Changes::new();
        the!("dom.event/time-stamp")
            .of(of.clone())
            .is(time)
            .assert(&mut changes);
        the!("dom.event.current-target.dataset/enable-sync")
            .of(of.clone())
            .is("tonk:enable-sync".parse::<Entity>().expect("marker entity"))
            .assert(&mut changes);
        the!("xyz.tonk.enable-sync/space")
            .of(of.clone())
            .is(subject.parse::<Entity>().expect("subject entity"))
            .assert(&mut changes);
        the!("xyz.tonk.enable-sync/remote")
            .of(of.clone())
            .is(remote.to_string())
            .assert(&mut changes);
        the!("xyz.tonk.enable-sync/revocation-url")
            .of(of.clone())
            .is("https://relay.example.test/revocations".to_string())
            .assert(&mut changes);
        if share {
            the!("xyz.tonk.enable-sync/share")
                .of(of)
                .is("tonk:share".parse::<Entity>().expect("share entity"))
                .assert(&mut changes);
        }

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

    /// Build a one-entity transient `RemoveSpace{this, subject}` batch —
    /// the facts the Hub's delete-confirm form asserts. Mirrors
    /// `profile_rename_transient`: the `data-remove` marker attribute
    /// (`dom.event.current-target.dataset/remove`) carries the target
    /// subject DID as its value and is the command's whole payload (see
    /// `tonk_schema::command::RemoveSpace`).
    fn remove_space_transient(of: &str, subject: &dialog_varsig::Did) -> dialog_corpus::Changes {
        use dialog_corpus::{Entity, Statement};
        use dialog_query::the;
        use tonk_schema::prelude::DidExt as _;

        let entity: Entity = of.parse().expect("entity URI");
        let mut changes = dialog_corpus::Changes::new();
        the!("dom.event.current-target.dataset/remove")
            .of(entity)
            .is(subject.this())
            .assert(&mut changes);
        changes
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

        let changes = remove_space_transient("did:key:zRemoveWrongOrigin", &subject);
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

#[cfg(test)]
mod seed_tests {
    /// The attribute names a set of instructions writes — what a record
    /// test asserts over, since `Instruction` is not `Debug`.
    #[cfg(any(all(target_arch = "wasm32", target_os = "unknown"), test))]
    fn attributes_of(facts: &[dialog_corpus::Instruction]) -> Vec<String> {
        facts
            .iter()
            .map(|instruction| match instruction {
                dialog_corpus::Instruction::Assert(artifact, _)
                | dialog_corpus::Instruction::Retract(artifact) => artifact.the.to_string(),
            })
            .collect()
    }

    /// A seed's identity is the hash of its bytes, so two devices
    /// installing the same seed derive the same entity and converge.
    #[test]
    fn it_identifies_a_seed_by_its_content() {
        let one = super::seed_version("concept!: &a\n");
        let same = super::seed_version("concept!: &a\n");
        let other = super::seed_version("concept!: &b\n");

        assert_eq!(one, same, "the same bytes give the same identity");
        assert_ne!(one, other, "different bytes give a different identity");
        assert!(
            one.parse::<dialog_corpus::Entity>().is_ok(),
            "the identity must be a usable entity: {one}"
        );
    }

    /// The record is the seed's identity, where it came from, what it
    /// replaced, and the commit it landed in — nothing about what it
    /// installed, which that commit's history already carries.
    #[test]
    fn it_records_where_a_seed_came_from_and_where_it_landed() {
        let facts = super::seed_record_facts(
            "seed:v",
            "/library/core.yaml",
            super::SEED_NONE,
            super::SEED_NONE,
            "version-bytes",
        );
        let rendered = attributes_of(&facts).join(" ");

        assert!(rendered.contains("seed/version"), "{rendered}");
        assert!(rendered.contains("seed/prior"), "{rendered}");
        assert!(rendered.contains("seed/source"), "{rendered}");
        assert!(
            !rendered.contains("route"),
            "routes are read from the commit's history, not recorded: {rendered}"
        );
    }

    /// The record is TWO concepts on one entity: what the seed is
    /// (`seed/available`) and that this space runs it (`seed/installed`).
    ///
    /// A seed a check merely found asserts only the first, so a waiting
    /// update can never be mistaken for an installed one.
    #[test]
    fn it_splits_a_seed_record_into_identity_and_install() {
        let facts = super::seed_record_facts(
            "seed:v",
            "/library/core.yaml",
            super::SEED_NONE,
            super::SEED_NONE,
            "version-bytes",
        );

        let attributes: Vec<String> = facts
            .iter()
            .map(|instruction| match instruction {
                dialog_corpus::Instruction::Assert(artifact, _)
                | dialog_corpus::Instruction::Retract(artifact) => artifact.the.to_string(),
            })
            .collect();

        // Identity half: true of any seed, installed or merely fetched.
        assert!(
            attributes.iter().any(|the| the.contains("seed/source")),
            "{attributes:?}"
        );
        // Install half: only ever true of a seed a space is running.
        assert!(
            attributes.iter().any(|the| the.contains("seed/version")),
            "{attributes:?}"
        );
        assert!(
            attributes.iter().any(|the| the.contains("seed/prior")),
            "{attributes:?}"
        );
    }

    /// The round-trip a seed record depends on: a version encodes and
    /// decodes exactly, so an upgrade can find the revision it must
    /// withdraw. The entity cannot do this — it is a one-way hash.
    #[test]
    fn it_round_trips_a_seed_revision() {
        use dialog_corpus::history::{Edition, Origin, Version};

        let version = Version::new(Origin::from([7u8; 32]), Edition::new(3));

        let encoded = super::encode_seed_version(&version);
        let decoded = super::decode_seed_version(&encoded).expect("the encoding round-trips");

        assert_eq!(decoded, version);
        assert!(
            super::decode_seed_version("not-a-version").is_none(),
            "a value that is not a version decodes to nothing rather than a wrong one"
        );
    }

    /// An upgrade follows the space's OWN seed source, not the shipped
    /// one.
    ///
    /// A space on a custom seed must not be dragged onto `core.yaml` the
    /// next time it is opened — comparing against the shipped library
    /// unconditionally did exactly that.
    #[test]
    fn it_records_the_source_it_upgrades_from() {
        let facts = super::seed_record_facts(
            "seed:v",
            "/library/custom.yaml",
            "seed:prior",
            "seed:prior",
            "revision-bytes",
        );
        let rendered = attributes_of(&facts).join(" ");

        assert!(
            !facts.is_empty(),
            "the record carries the source it came from, so the next upgrade \
             re-fetches THAT: {rendered}"
        );
        assert!(
            rendered.contains("seed/prior"),
            "and the seed it replaced, so the chain is walkable: {rendered}"
        );
    }

    /// A check reports whether an update is waiting, without installing
    /// one.
    ///
    /// The three answers a view has to tell apart: a space already on the
    /// shipped seed, one with a newer seed waiting, and one whose seed
    /// predates the record — which cannot be upgraded at all, since
    /// nothing names its definitions to withdraw.
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    #[dialog_common::test]
    async fn it_reports_whether_an_update_is_waiting() {
        const LIBRARY: &str = include_str!("../../../tonk-core/assets/library/core.yaml");

        let (app, state, _lsp) =
            crate::router::api_router_with_state(crate::router::tests::test_state().await);
        let key = crate::router::tests::put_repo(&app, "seed-check").await;
        let tonk = state.read().await;

        let subject: dialog_varsig::Did = {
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

        let replica = tonk_schema::Replica::new(tonk.profile.did(), subject.clone())
            .this()
            .clone();

        /// Why the last check on this device failed, if it did.
        async fn failure_of(
            tonk: &crate::worker::TonkState,
            replica: &dialog_corpus::Entity,
        ) -> Option<String> {
            use dialog_query::{Output as _, Query, Term};

            let main = tonk
                .reactor
                .profile_repository()
                .branch(&tonk.active_branch)
                .acquire(&tonk.operator)
                .await
                .expect("profile main acquires");
            let rows: Vec<tonk_schema::ReplicaCheckFailure> = main
                .handle()
                .query()
                .select(Query::<tonk_schema::ReplicaCheckFailure> {
                    this: Term::from(replica.clone()),
                    failure: Term::var("failure"),
                })
                .perform(&tonk.operator)
                .try_vec()
                .await
                .expect("check failure query");
            rows.into_iter().next().map(|row| row.failure.0)
        }

        /// Whether a check is still marked in flight on this device.
        async fn checking(
            tonk: &crate::worker::TonkState,
            replica: &dialog_corpus::Entity,
        ) -> bool {
            use dialog_query::{Output as _, Query, Term};

            let main = tonk
                .reactor
                .profile_repository()
                .branch(&tonk.active_branch)
                .acquire(&tonk.operator)
                .await
                .expect("profile main acquires");
            let rows: Vec<tonk_schema::ReplicaChecking> = main
                .handle()
                .query()
                .select(Query::<tonk_schema::ReplicaChecking> {
                    this: Term::from(replica.clone()),
                    checking: Term::var("checking"),
                })
                .perform(&tonk.operator)
                .try_vec()
                .await
                .expect("checking query");
            !rows.is_empty()
        }

        let check: dialog_corpus::Entity = "check:one".parse().expect("an entity");

        // No record: the space predates one. That is not a failure —
        // nothing names its definitions, so there is simply nothing to
        // offer, and no failure is recorded for it.
        super::check_seed_update(&tonk, &subject, check.clone())
            .await
            .expect("the check runs");
        assert_eq!(
            failure_of(&tonk, &replica).await,
            None,
            "a space with no seed record is not a failed check"
        );
        assert!(
            !checking(&tonk, &replica).await,
            "the in-flight marker is retracted once the check settles"
        );

        // Install the shipped seed, recording it the way creation does.
        super::install_fresh_seed(&tonk, &key, "main", LIBRARY, &[])
            .await
            .expect("the seed installs");

        // With a record but no served library, the check could not look.
        // That IS a failure, and it is recorded as one — distinct from
        // being up to date, so a view never claims a space is current
        // when it simply could not fetch. (The harness serves no assets.)
        super::check_seed_update(&tonk, &subject, check)
            .await
            .expect("the check runs");
        let failure = failure_of(&tonk, &replica)
            .await
            .expect("an unfetchable source records why");
        assert!(
            failure.contains("could not fetch"),
            "the failure says what went wrong rather than a bare case: {failure}"
        );
        assert!(
            !checking(&tonk, &replica).await,
            "a failed check still clears the in-flight marker"
        );
    }

    /// A seed record names the very commit that carries its library.
    ///
    /// This is what makes an upgrade work: the record names the commit
    /// that installed the library, and an upgrade reverts THAT commit. If
    /// the two ever diverged, the record would point at a revision that
    /// never existed and the next upgrade would withdraw nothing.
    ///
    /// The version is not predicted. The library's commit stages — minted
    /// but not published — so the version handed to the record is a fact
    /// about a commit that has already happened, and a single publish
    /// makes the library and its record visible together.
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    #[dialog_common::test]
    async fn it_records_the_commit_that_carries_it() {
        use dialog_query::{Output as _, Query, Term};

        let (app, state, _lsp) =
            crate::router::api_router_with_state(crate::router::tests::test_state().await);
        let key = crate::router::tests::put_repo(&app, "seed-self-named").await;
        let tonk = state.read().await;

        const LIBRARY: &str = include_str!("../../../tonk-core/assets/library/core.yaml");
        let seed = super::seed_version(LIBRARY);

        super::install_fresh_seed(&tonk, &key, "main", LIBRARY, &[])
            .await
            .expect("the library seeds");

        // The recorded version must name a commit that really exists, and
        // whose history carries the library's own claims — that history is
        // what an upgrade inverts.
        let session = tonk
            .reactor
            .repository(&key)
            .branch(super::CONTENT_BRANCH)
            .acquire(&tonk.operator)
            .await
            .expect("the branch acquires");
        let installed: Vec<tonk_schema::SeedInstall> = session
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
            .expect("the install record reads");
        let record = installed.into_iter().next().expect("the seed is recorded");
        assert_eq!(
            record.this.to_string(),
            seed,
            "the record is keyed on the hash of the bytes installed"
        );

        let version =
            super::decode_seed_version(&record.version.0).expect("the recorded version decodes");
        let claims = super::assertions_at_version(&tonk, &session, &record.version.0)
            .await
            .expect("the recorded commit has a history");
        assert!(
            claims
                .iter()
                .any(|claim| claim.the.as_str() == "xyz.tonk.route/concept"),
            "the recorded version names the commit that installed the \
             library, so its history lists the routes it wrote: {version:?}"
        );
    }

    /// An upgrade withdraws what the previous seed asserted and installs
    /// the new one.
    ///
    /// The hazard this pins: the two seeds overlap, and a fact both carry
    /// is retracted by the uninstall and asserted again by the install. If
    /// the retraction won, every shared definition would vanish. And a fact
    /// only the old seed had must actually go, or a space accretes
    /// definitions forever.
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    #[dialog_common::test]
    async fn it_replaces_the_previous_seed_without_stranding_facts() {
        use dialog_query::{Output as _, Query, Term};

        let (app, state, _lsp) =
            crate::router::api_router_with_state(crate::router::tests::test_state().await);
        let key = crate::router::tests::put_repo(&app, "seed-upgrade").await;
        let tonk = state.read().await;

        // An "old seed": two routes, one of which the new seed keeps.
        let old = r#"route!: &probe/kept
  this: id:probe/kept
  path: "/kept"
  concept: tonk:blank

route!: &probe/dropped
  this: id:probe/dropped
  path: "/dropped"
  concept: tonk:blank
"#;
        let library = include_str!("../../../tonk-core/assets/library/core.yaml");
        super::install_fresh_seed(&tonk, &key, "main", &format!("{library}\n{old}"), &[])
            .await
            .expect("the old seed installs");

        // The "new seed": keeps one route, drops the other.
        let new = r#"route!: &probe/kept
  this: id:probe/kept
  path: "/kept"
  concept: tonk:blank
"#;
        let (key, session, installed) = super::installed_seed(&tonk, &key)
            .await
            .expect("the install record reads")
            .expect("the old seed is recorded");
        assert!(
            super::install_seed(
                &tonk,
                &key,
                &session,
                installed,
                format!("{library}\n{new}")
            )
            .await
            .expect("the upgrade commits"),
            "a different library is an upgrade"
        );

        let routes: Vec<tonk_schema::Route> = session
            .handle()
            .query()
            .select(Query::<tonk_schema::Route> {
                this: Term::var("this"),
                path: Term::var("path"),
                concept: Term::var("concept"),
            })
            .perform(&tonk.operator)
            .try_vec()
            .await
            .expect("route query");
        let paths: Vec<String> = routes.into_iter().map(|route| route.path.0).collect();

        assert!(
            paths.iter().any(|path| path == "/kept"),
            "a definition both seeds carry survives the retract-then-assert: {paths:?}"
        );
        assert!(
            !paths.iter().any(|path| path == "/dropped"),
            "a definition only the old seed had is withdrawn: {paths:?}"
        );
    }

    /// Both shipped libraries must EVALUATE against a real branch, not
    /// merely analyze.
    ///
    /// The shipped-libraries test in tonk-analyzer only analyzes them, and
    /// analysis passes documents that evaluation rejects — an unbound
    /// variable in a rule, a field the concept does not declare. Both have
    /// now shipped broken: a seed that fails takes space creation with it,
    /// and the creator is left on the Hub with no redirect and no space.
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    #[dialog_common::test]
    async fn it_evaluates_both_shipped_libraries() {
        const CORE: &str = include_str!("../../../tonk-core/assets/library/core.yaml");
        // Sent as plain notation, which has no location to include from.
        let profile = crate::router::library::inline_includes(include_str!(
            "../../../tonk-core/assets/library/profile.yaml"
        ));

        let (app, state, _lsp) =
            crate::router::api_router_with_state(crate::router::tests::test_state().await);

        for (name, library, url) in [
            ("core", CORE, super::STANDARD_LIBRARY_URL),
            ("profile", profile.as_str(), super::PROFILE_LIBRARY_URL),
        ] {
            let key = crate::router::tests::put_repo(&app, &format!("eval-{name}")).await;
            let tonk = state.read().await;

            let outcome = crate::router::evaluate::evaluate_body(
                &tonk,
                &key,
                "main",
                library.to_owned(),
                true,
            )
            .await;
            assert!(outcome.is_ok(), "{name}.yaml must evaluate: {outcome:?}");

            let outcome = outcome.expect("evaluated");
            let version = outcome
                .revision_after
                .expect("a committing seed has a revision")
                .version();
            let facts = super::seed_record_facts(
                &super::seed_version(library),
                url,
                super::SEED_NONE,
                super::SEED_NONE,
                &super::encode_seed_version(&version),
            );
            assert!(
                !facts.is_empty(),
                "{name}.yaml's seed record must produce facts"
            );
        }
    }

    /// Seed a branch the way creation does and read the routes back.
    ///
    /// The end-to-end check the unit tests around it kept missing: the
    /// body can parse, the command can analyze, the rule can install — and
    /// a space can still hold no route at all. Every route core ships is
    /// written, and nothing of the commands that carried them stays.
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    #[dialog_common::test]
    async fn it_records_every_seeded_component_on_the_branch() {
        use dialog_corpus::Selector;
        use dialog_query::{Output as _, Query, Term};
        use futures_util::StreamExt as _;

        const LIBRARY: &str = include_str!("../../../tonk-core/assets/library/core.yaml");

        let (app, state, _lsp) =
            crate::router::api_router_with_state(crate::router::tests::test_state().await);
        let key = crate::router::tests::put_repo(&app, "seed-components").await;

        let tonk = state.read().await;

        super::install_fresh_seed(&tonk, &key, "main", LIBRARY, &[])
            .await
            .expect("the library and its record commit together");

        let session = tonk
            .reactor
            .repository(&key)
            .branch("main")
            .acquire(&tonk.operator)
            .await
            .expect("main acquires");

        let mut paths: Vec<String> = session
            .handle()
            .query()
            .select(Query::<tonk_schema::Route> {
                this: Term::var("this"),
                path: Term::var("path"),
                concept: Term::var("concept"),
            })
            .perform(&tonk.operator)
            .try_vec()
            .await
            .expect("route query")
            .into_iter()
            .map(|route| route.path.0)
            .collect();
        paths.sort();
        assert_eq!(
            paths,
            [
                "/",
                "/{*entity}@{*model}",
                "/{*entity}@{*model}!{*view}",
                "/{*model}"
            ],
            "every route core ships is written"
        );

        let commands = session
            .handle()
            .claims()
            .select(Selector::new().the("xyz.tonk.seed-route/path".parse().expect("attribute")))
            .perform(&tonk.operator)
            .await
            .expect("command query");
        tokio::pin!(commands);
        assert!(
            commands.next().await.is_none(),
            "the commands that carried the routes leave nothing behind"
        );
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
            .handle()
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
            .handle()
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
        dialog_capability::Provider::<AgentHandoffRequest>::execute(
            &profile,
            AgentHandoffRequest {
                fresh: true,
                space: Some(selected_did.to_string()),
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
        let refused = dialog_capability::Provider::<AgentHandoffRequest>::execute(
            &selected_space,
            AgentHandoffRequest {
                fresh: true,
                space: Some(other_did.to_string()),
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

/// What the mount-time seed upgrade does to a space people have built in.
///
/// B-09: the 2026-09-30 deploys to production left spaces blank. Every
/// space mounted after a release whose `core.yaml` differed ran
/// [`upgrade_seed`], which withdrew everything its install commit had
/// asserted and evaluated the whole new library over the space, in one
/// commit. Three things followed:
///
/// - The library's `name!: id:tonk/space -> tonk:blank` is a
///   cardinality-one replace, so evaluating it again superseded the home an
///   agent had pointed at its own app: the space rendered the blank canvas.
/// - The install commit also carried the space's name, which the upgrade
///   withdrew and nothing re-asserted.
/// - A commit records only what it changes, so a definition carried over
///   unchanged is not in the upgrade's history, which is all the next
///   upgrade reads. A field or route a later release drops then stays.
///
/// An upgrade is now an uninstall and an install in commits of their own:
/// the install commit holds the whole library, the library ships what a
/// space may change as defaults a rule applies only where the space has not,
/// and the name rides the record. Spaces installed the old way are pinned
/// here against the exact `core.yaml` production shipped before the release.
#[cfg(test)]
mod seed_upgrade_tests {
    use super::*;
    use tonk_schema::meta::Name;

    /// `core.yaml` as production (`561b4b7`) seeded spaces before v0.6.16.
    const PRODUCTION_CORE: &str = include_str!("../../tests/fixtures/core-before-v0.6.16.yaml");

    /// The `core.yaml` this worker ships.
    const CORE: &str = include_str!("../../../tonk-core/assets/library/core.yaml");

    /// An app built into a space the way `tonk` builds one: its model, a
    /// home concept and view over it, and the `name!:` that re-points
    /// `id:tonk/space` at that home (`tonk-cli`'s `build_home_recipe`).
    const AGENT_APP: &str = r#"
concept!: &plot
  this: garden:plot
  description: "A garden plot."
  with:
    label:
      description: "What is planted."
      the: xyz.example.plot/label
      as: text
      cardinality: :one

concept!: &space-home
  this: space:home
  description: "The space home page, keyed by the repository's own subject DID."
  with:
    subject:
      description: "The repository's subject DID."
      the: dialog.replica/subject
      as: entity

view!:
  this: space:home
  show:
    ui: |
      <tonk-display model=plot />

name!:
  this: id:tonk/space
  entity: space:home
"#;

    /// A claim's `(attribute, entity, value)`.
    type Triple = (String, String, String);

    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    async fn test_state() -> TonkState {
        super::profile_library_tests::test_state().await
    }

    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    async fn test_state() -> TonkState {
        crate::router::tests::test_state_without_root().await
    }

    /// A space with a content branch and nothing installed on it.
    async fn empty_space(tonk: &TonkState, name: &str) -> (String, Did) {
        let repository = create_repository(
            tonk,
            name,
            &RepositoryConfiguration::default()
                .branch(CONTENT_BRANCH, BranchConfiguration::default()),
        )
        .await
        .expect("the space creates");
        let subject = repository.did();
        (subject.repo_key().to_owned(), subject)
    }

    /// Create a space the way `seed_and_initialize` does: `library` in an
    /// install commit, its record and the space's name in the next.
    async fn new_space(tonk: &TonkState, library: &str, name: &str) -> (String, Did) {
        let (key, subject) = empty_space(tonk, name).await;
        let own = repository_name_claims(&subject, name, None).expect("the name encodes");
        install_fresh_seed(tonk, &key, CONTENT_BRANCH, library, &own)
            .await
            .expect("the library installs");
        (key, subject)
    }

    /// Create a space the way releases before complete installs did:
    /// `library` and the space's name in one install commit, its record in
    /// the next.
    async fn legacy_space(tonk: &TonkState, library: &str, name: &str) -> (String, Did) {
        let (key, subject) = empty_space(tonk, name).await;
        let seed = seed_version(library);
        let body = format!(
            "{library}\n{}",
            repository_name_body(&subject, name, None).expect("the name encodes")
        );
        super::super::evaluate::evaluate_body_recording(
            tonk,
            &key,
            CONTENT_BRANCH,
            body,
            &|minted| {
                seed_record_facts(
                    &seed,
                    STANDARD_LIBRARY_URL,
                    SEED_NONE,
                    SEED_NONE,
                    &encode_seed_version(minted),
                )
            },
        )
        .await
        .expect("the library installs");
        (key, subject)
    }

    async fn author(tonk: &TonkState, key: &str, document: &str) {
        super::super::evaluate::evaluate_body(tonk, key, CONTENT_BRANCH, document.to_owned(), true)
            .await
            .expect("the authored document commits");
    }

    /// Install `library` over whatever seed the space runs, as a worker
    /// shipping it would on mount.
    async fn install(tonk: &TonkState, key: &str, library: &str) -> bool {
        let (key, session, current) = installed_seed(tonk, key)
            .await
            .expect("the seed record reads")
            .expect("the space runs a recorded seed");
        install_seed(tonk, &key, &session, current, library.to_owned())
            .await
            .expect("the install commits")
    }

    /// Upgrade the way releases before complete installs did: withdraw what
    /// the last install asserted and evaluate the whole library over the
    /// space in the same commit, which then records only what changed. They
    /// only ever upgraded a space recorded the way they record one.
    async fn replay(tonk: &TonkState, key: &str, library: &str) {
        let (key, session, current) = installed_seed(tonk, key)
            .await
            .expect("the seed record reads")
            .expect("the space runs a recorded seed");
        let mut retract = prior_seed_retractions(tonk, &session, &current.version)
            .await
            .expect("the install's history reads");
        retract.extend(
            live_install_records_in(tonk, &session, "main")
                .await
                .expect("the install records read"),
        );
        let shipped = seed_version(library);
        let prior = current.seed.to_string();
        let source = current.source.clone();
        let record = |minted: &dialog_corpus::history::Version| {
            seed_record_facts(
                &shipped,
                &source,
                &prior,
                &prior,
                &encode_seed_version(minted),
            )
        };
        super::super::evaluate::evaluate_with_retractions(
            tonk,
            &key,
            CONTENT_BRANCH,
            library.to_owned(),
            retract,
            &record,
        )
        .await
        .expect("the replay commits");
    }

    /// The record of the seed the space runs.
    async fn running(tonk: &TonkState, key: &str) -> InstalledSeed {
        installed_seed(tonk, key)
            .await
            .expect("the seed record reads")
            .expect("the space runs a recorded seed")
            .2
    }

    async fn content(tonk: &TonkState, key: &str) -> crate::reactor::BranchSession {
        tonk.reactor
            .repository(key)
            .branch(CONTENT_BRANCH)
            .acquire(&tonk.operator)
            .await
            .expect("the content branch opens")
    }

    /// What a published name currently points at, e.g. `tonk/space`.
    async fn referents(tonk: &TonkState, key: &str, name: &str) -> Vec<String> {
        let anchor: dialog_corpus::Entity = format!("id:{name}").parse().expect("anchor");
        content(tonk, key)
            .await
            .handle()
            .query()
            .select(Query::<Name> {
                this: Term::from(anchor),
                entity: Term::var("entity"),
            })
            .perform(&tonk.operator)
            .try_vec()
            .await
            .expect("name query")
            .into_iter()
            .map(|row| row.entity.0.to_string())
            .collect()
    }

    /// The name the space renders, from its own content branch.
    async fn space_names(tonk: &TonkState, key: &str, subject: &Did) -> Vec<String> {
        let this: dialog_corpus::Entity = subject.as_str().parse().expect("subject entity");
        content(tonk, key)
            .await
            .handle()
            .query()
            .select(Query::<RepositoryName> {
                this: Term::from(this),
                name: Term::var("name"),
            })
            .perform(&tonk.operator)
            .try_vec()
            .await
            .expect("repository-name query")
            .into_iter()
            .map(|row| row.name.0)
            .collect()
    }

    /// Whether the concept `this` declares a field named `field`.
    async fn declares(tonk: &TonkState, key: &str, this: &str, field: &str) -> bool {
        use dialog_corpus::Selector;
        use futures_util::StreamExt as _;

        let session = content(tonk, key).await;
        let stream = session
            .handle()
            .claims()
            .select(
                Selector::new()
                    .the(format!("db.concept.with/{field}").parse().expect("field"))
                    .of(this.parse().expect("concept entity")),
            )
            .perform(&tonk.operator)
            .await
            .expect("field query");
        tokio::pin!(stream);
        stream.next().await.is_some()
    }

    /// How many install records a release from before could read.
    async fn legacy_records(tonk: &TonkState, key: &str) -> usize {
        content(tonk, key)
            .await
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
            .expect("install record query")
            .len()
    }

    /// The claims the commit that installed the running seed asserted.
    async fn installed_claims(tonk: &TonkState, key: &str) -> std::collections::HashSet<Triple> {
        let current = running(tonk, key).await;
        assertions_at_version(tonk, &content(tonk, key).await, &current.version)
            .await
            .expect("the install's history reads")
            .iter()
            .map(claim_identity)
            .collect()
    }

    /// Every claim `library` commits, analyzed on its own.
    async fn durable_claims(library: &str) -> std::collections::HashSet<Triple> {
        library_assertions(library, "library")
            .await
            .expect("the library analyzes")
            .iter()
            .map(claim_identity)
            .collect()
    }

    /// Every entity `library` writes on, the ones its commands make the rules
    /// write routes on included.
    async fn library_entities(library: &str) -> Vec<String> {
        let claims = library_claims(library, "library")
            .await
            .expect("the library analyzes");
        claims
            .durable
            .iter()
            .chain(&claims.transient)
            .map(|claim| claim.of.to_string())
            .collect()
    }

    /// The claims of `library` its install commit is missing.
    async fn missing_from_install(tonk: &TonkState, key: &str, library: &str) -> Vec<Triple> {
        let installed = installed_claims(tonk, key).await;
        let mut missing: Vec<Triple> = durable_claims(library)
            .await
            .into_iter()
            .filter(|claim| !installed.contains(claim))
            .collect();
        missing.sort();
        missing
    }

    /// Every live claim on `entities`.
    async fn state_of(
        tonk: &TonkState,
        key: &str,
        entities: &[&str],
    ) -> std::collections::HashSet<Triple> {
        live_claims(tonk, &content(tonk, key).await, entities)
            .await
            .expect("the claims read")
            .iter()
            .map(claim_identity)
            .collect()
    }

    /// What the space's routes at `path` mount, sorted.
    async fn routes_at(tonk: &TonkState, key: &str, path: &str) -> Vec<String> {
        let mut concepts: Vec<String> = content(tonk, key)
            .await
            .handle()
            .query()
            .select(Query::<tonk_schema::Route> {
                this: Term::var("this"),
                path: Term::var("path"),
                concept: Term::var("concept"),
            })
            .perform(&tonk.operator)
            .try_vec()
            .await
            .expect("route query")
            .into_iter()
            .filter(|route| route.path.0 == path)
            .map(|route| route.concept.0.to_string())
            .collect();
        concepts.sort();
        concepts
    }

    /// What the router mounts for `path`.
    async fn resolved(tonk: &TonkState, key: &str, path: &str) -> Option<String> {
        let session = content(tonk, key).await;
        let route = super::super::session::matched_route(tonk, &session, path).await?;
        session
            .handle()
            .query()
            .select(Query::<tonk_schema::Route> {
                this: Term::from(route),
                path: Term::var("path"),
                concept: Term::var("concept"),
            })
            .perform(&tonk.operator)
            .try_vec()
            .await
            .expect("route query")
            .into_iter()
            .next()
            .map(|route| route.concept.0.to_string())
    }

    /// A concept `probe:thing` declaring `fields`, as a library would.
    fn probe(fields: &[&str]) -> String {
        let mut text = String::from(
            "concept!: &probe-thing\n  this: probe:thing\n  description: \"A probe.\"\n  with:\n",
        );
        for field in fields {
            text.push_str(&format!(
                "    {field}:\n      description: \"{field}\"\n      the: probe.thing/{field}\n      as: text\n      cardinality: :one\n"
            ));
        }
        text
    }

    /// Core shipping a route at `/probe` mounting `probe:{concept}`.
    fn routing(concept: &str) -> String {
        format!("{CORE}\nseed/route!:\n  path: \"/probe\"\n  concept: probe:{concept}\n")
    }

    /// A new space's install commit holds its whole library and nothing
    /// about the space, and its record says so. The name rides the record's
    /// commit, where reverting the install cannot reach it.
    #[dialog_common::test]
    async fn a_new_space_installs_its_whole_library_apart_from_its_name() {
        let tonk = test_state().await;
        let (key, subject) = new_space(&tonk, CORE, "Garden").await;

        assert!(running(&tonk, &key).await.complete);
        assert_eq!(
            missing_from_install(&tonk, &key, CORE).await,
            Vec::<Triple>::new()
        );
        assert!(
            !installed_claims(&tonk, &key)
                .await
                .iter()
                .any(|(_, of, _)| of == subject.as_str()),
            "the install commit says nothing about the space itself"
        );
        assert_eq!(space_names(&tonk, &key, &subject).await, ["Garden"]);
    }

    /// The routes and home a library ships are commands: the rules they
    /// trigger write what the space has not, and nothing of the commands
    /// themselves is kept, on install or upgrade.
    #[dialog_common::test]
    async fn a_library_keeps_nothing_of_its_commands() {
        use dialog_corpus::Selector;
        use futures_util::StreamExt as _;

        async fn kept(tonk: &TonkState, key: &str, attribute: &str) -> bool {
            let session = content(tonk, key).await;
            let stream = session
                .handle()
                .claims()
                .select(Selector::new().the(attribute.parse().expect("attribute")))
                .perform(&tonk.operator)
                .await
                .expect("claim query");
            tokio::pin!(stream);
            stream.next().await.is_some()
        }

        let tonk = test_state().await;
        let (key, _) = new_space(&tonk, CORE, "Garden").await;
        assert!(install(&tonk, &key, &format!("{CORE}\n# the next release\n")).await);

        assert_eq!(routes_at(&tonk, &key, "/").await, ["tonk:workspace/shell"]);
        assert_eq!(referents(&tonk, &key, "tonk/space").await, ["tonk:blank"]);
        for attribute in [
            "xyz.tonk.seed-route/path",
            "xyz.tonk.seed-route/concept",
            "xyz.tonk.seed-name/entity",
        ] {
            assert!(
                !kept(&tonk, &key, attribute).await,
                "{attribute} is a command's, and nothing keeps it"
            );
        }
    }

    /// An upgrade reverts the install before it in a commit of its own, so
    /// its own commit records the whole library again, what the two share
    /// included. Reverted and asserted in one commit, a shared claim records
    /// nothing, and the upgrade after could not revert it.
    #[dialog_common::test]
    async fn an_upgrade_records_its_whole_library() {
        let tonk = test_state().await;
        let (key, _) = legacy_space(&tonk, PRODUCTION_CORE, "Garden").await;
        assert!(
            !running(&tonk, &key).await.complete,
            "an install recorded the way releases before did is not complete"
        );

        let next = format!("{CORE}\n# the next release\n");
        for library in [CORE, next.as_str()] {
            assert!(install(&tonk, &key, library).await);
            assert!(running(&tonk, &key).await.complete);
            assert_eq!(
                missing_from_install(&tonk, &key, library).await,
                Vec::<Triple>::new()
            );
        }
    }

    /// However a space's earlier releases installed their libraries, an
    /// upgrade leaves it holding what a fresh install of the same library
    /// holds: nothing of the libraries before, nothing missing.
    #[dialog_common::test]
    async fn an_upgraded_space_holds_what_a_fresh_install_holds() {
        let tonk = test_state().await;
        let (fresh, _) = new_space(&tonk, CORE, "Fresh").await;
        let (upgraded, _) = legacy_space(&tonk, PRODUCTION_CORE, "Upgraded").await;
        replay(
            &tonk,
            &upgraded,
            &format!("{PRODUCTION_CORE}\n# a release that upgraded in one commit\n"),
        )
        .await;
        assert!(install(&tonk, &upgraded, CORE).await);

        let mut entities: Vec<String> = library_entities(PRODUCTION_CORE)
            .await
            .into_iter()
            .chain(library_entities(CORE).await)
            .chain(LEGACY_ROUTES.iter().map(|route| route.to_string()))
            .collect();
        entities.sort();
        entities.dedup();
        let entities: Vec<&str> = entities.iter().map(String::as_str).collect();
        let fresh = state_of(&tonk, &fresh, &entities).await;
        let upgraded = state_of(&tonk, &upgraded, &entities).await;
        let mut left: Vec<&Triple> = upgraded.difference(&fresh).collect();
        let mut lacking: Vec<&Triple> = fresh.difference(&upgraded).collect();
        left.sort();
        lacking.sort();
        assert!(
            left.is_empty(),
            "left over from earlier libraries: {left:?}"
        );
        assert!(lacking.is_empty(), "missing after the upgrade: {lacking:?}");
    }

    /// A library of one unnamed concept over one attribute.
    const NOTES: &str = r#"
concept!: &note
  description: A note.
  with:
    title:
      description: The note's title.
      the: xyz.example.note/title
      as: text
"#;

    /// What a template writes over the library, the way the discovery
    /// installer's home recipe does: a home concept of its own whose field
    /// reads the library's attribute, and the space's `/` routed to the
    /// library's concept.
    const TEMPLATE: &str = r#"
concept!: &space-home
  this: space:home
  description: The space home page.
  with:
    title:
      description: The home's title.
      the: xyz.example.note/title
      as: text

route!:
  path: "/"
  concept: note
"#;

    /// `claims` under the identities `earlier` maps each current one to.
    fn under_earlier_identities(
        claims: Vec<super::super::claim::RawClaim>,
        earlier: &HashMap<dialog_corpus::Entity, dialog_corpus::Entity>,
    ) -> Vec<super::super::claim::RawClaim> {
        claims
            .into_iter()
            .map(|mut claim| {
                if let Some(then) = earlier.get(&claim.of) {
                    claim.of = then.clone();
                }
                if let dialog_corpus::Value::Entity(entity) = &claim.is
                    && let Some(then) = earlier.get(entity)
                {
                    claim.is = dialog_corpus::Value::Entity(then.clone());
                }
                claim
            })
            .collect()
    }

    /// A space the release before select policies seeded with `library` and
    /// then `template`: what this release writes for both, under the
    /// identities that release gave the library's attributes and unnamed
    /// concepts. Returns the space and each `(identity then, identity now)`.
    async fn earlier_template_space(
        tonk: &TonkState,
        library: &str,
        template: &str,
    ) -> (String, Vec<(dialog_corpus::Entity, dialog_corpus::Entity)>) {
        let (key, subject) = empty_space(tonk, "Template").await;
        let install = library_claims(library, "library")
            .await
            .expect("the library analyzes");
        let mut facts: identity::Facts = HashMap::new();
        for claim in &install.durable {
            facts
                .entry(claim.of.clone())
                .or_default()
                .push((claim.the.clone(), claim.is.clone()));
        }
        let moves = identity::moves_in(&facts);
        let earlier: HashMap<_, _> = moves
            .iter()
            .map(|(then, now)| (now.clone(), then.clone()))
            .collect();
        let install = LibraryClaims {
            durable: under_earlier_identities(install.durable, &earlier),
            transient: install.transient,
        };
        let seed = seed_version(&format!(
            "{library}\n# the release before select policies\n"
        ));
        let record = |installed: &dialog_corpus::history::Version| {
            installed_seed_facts(&seed, STANDARD_LIBRARY_URL, SEED_NONE, installed)
        };
        let own = repository_name_claims(&subject, "Template", None).expect("the name encodes");
        let session = content(tonk, &key).await;
        stage_reinstall(tonk, &session, &[], &install, &record, &own)
            .await
            .expect("the library installs");

        let seeded = library_claims_after(Some(library), template, "template")
            .await
            .expect("the template analyzes");
        let mut transaction = session.handle().transaction();
        for claim in under_earlier_identities(seeded.durable, &earlier) {
            transaction = transaction.assert(claim);
        }
        transaction
            .commit()
            .perform(&tonk.operator)
            .await
            .expect("the template commits")
            .publish()
            .perform(&tonk.operator)
            .await
            .expect("the template publishes");
        (key, moves)
    }

    /// Every live claim on the space whose value is `entity`.
    async fn naming(tonk: &TonkState, key: &str, entity: &dialog_corpus::Entity) -> Vec<Triple> {
        use futures_util::StreamExt as _;
        let session = content(tonk, key).await;
        let stream = session
            .handle()
            .claims()
            .select(dialog_corpus::Selector::new().is(dialog_corpus::Value::Entity(entity.clone())))
            .perform(&tonk.operator)
            .await
            .expect("the claims read");
        futures_util::pin_mut!(stream);
        let mut claims = Vec::new();
        while let Some(claim) = stream.next().await {
            let claim = claim
                .expect("a claim")
                .to_owned()
                .expect("the claim decodes");
            claims.push((
                claim.the.to_string(),
                claim.of.to_string(),
                format!("{:?}", claim.is),
            ));
        }
        claims
    }

    /// A space seeded by the release before select policies keeps what its
    /// template built on the library through the upgrade that moves the
    /// library to the identities this release gives it: the `/` it routed
    /// to a library concept mounts that concept, and its home concept's
    /// field reads the library's attribute. Nothing on the branch names an
    /// identity the upgrade withdrew.
    #[dialog_common::test]
    async fn an_upgrade_keeps_what_a_template_built_on_the_library() {
        let tonk = test_state().await;
        let library = format!("{CORE}\n{NOTES}");
        let (key, moves) = earlier_template_space(&tonk, &library, TEMPLATE).await;
        let notes = library_claims(NOTES, "notes")
            .await
            .expect("the notes analyze");
        let declaring = |the: &str| {
            notes
                .durable
                .iter()
                .find(|claim| claim.the.to_string() == the)
                .map(|claim| claim.of.clone())
                .expect("the notes declare it")
        };
        let moved = |now: dialog_corpus::Entity| {
            moves
                .iter()
                .find(|(_, current)| *current == now)
                .cloned()
                .expect("its identity moved")
        };
        let concept = moved(declaring("db.concept.with/title"));
        let attribute = moved(declaring("db.attribute/id"));
        assert!(
            routes_at(&tonk, &key, "/")
                .await
                .contains(&concept.0.to_string()),
            "before the upgrade the template's route names the earlier identity"
        );

        assert!(install(&tonk, &key, &library).await, "the space is behind");

        assert_eq!(
            routes_at(&tonk, &key, "/").await,
            [concept.1.to_string()],
            "the template's route follows the concept to its current identity"
        );
        assert_eq!(
            resolved(&tonk, &key, "/").await.as_deref(),
            Some(concept.1.as_str()),
            "the router mounts the concept the library now declares"
        );
        let concept_now = concept.1.to_string();
        let home = state_of(&tonk, &key, &[concept_now.as_str(), "space:home"]).await;
        let reads = |of: &str| {
            (
                "db.concept.with/title".to_owned(),
                of.to_owned(),
                format!("{:?}", dialog_corpus::Value::Entity(attribute.1.clone())),
            )
        };
        assert!(
            home.contains(&reads(&concept_now)),
            "the library's concept is defined at its current identity: {home:?}"
        );
        assert!(
            home.contains(&reads("space:home")),
            "the template's home reads the library's attribute at its current identity: {home:?}"
        );
        for (then, _) in &moves {
            assert_eq!(
                naming(&tonk, &key, then).await,
                Vec::<Triple>::new(),
                "nothing names the withdrawn identity {then}"
            );
        }
    }

    /// A template's app: one concept of its own, which its home renders.
    const APP: &str = r#"
concept!: &writer-app
  description: The app.
  with:
    title:
      description: The app's title.
      the: xyz.example.app/title
      as: text
"#;

    /// The attribute the concept `of` reads its `field` through.
    async fn field_attribute(
        tonk: &TonkState,
        key: &str,
        of: &str,
        field: &str,
    ) -> Option<dialog_corpus::Entity> {
        use futures_util::StreamExt as _;
        let session = content(tonk, key).await;
        let stream = session
            .handle()
            .claims()
            .select(
                dialog_corpus::Selector::new()
                    .the(
                        format!("db.concept.with/{field}")
                            .parse()
                            .expect("an attribute"),
                    )
                    .of(of.parse().expect("an entity")),
            )
            .perform(&tonk.operator)
            .await
            .expect("the claims read");
        futures_util::pin_mut!(stream);
        let claim = stream.next().await?.expect("a claim");
        match claim.to_owned().expect("the claim decodes").is {
            dialog_corpus::Value::Entity(attribute) => Some(attribute),
            _ => None,
        }
    }

    /// Whether `attribute` is declared on the space.
    async fn declared(tonk: &TonkState, key: &str, attribute: &dialog_corpus::Entity) -> bool {
        state_of(tonk, key, &[attribute.as_str()])
            .await
            .iter()
            .any(|(the, _, _)| the == "db.attribute/id")
    }

    /// A space a discovery template seeded under the release before select
    /// policies keeps the home the installer wrote for it through the upgrade
    /// that moves core to this release's identities: `tonk/space` still names
    /// `space:home`, and the home's `subject` field reads
    /// `dialog.replica/subject`, which core declares, where core declares it
    /// now. Before re-keying, the field named the identity the upgrade
    /// withdrew, so the home concept could not be rebuilt and the space
    /// rendered "Model not found".
    #[dialog_common::test]
    async fn an_upgrade_keeps_the_home_the_discovery_installer_wrote() {
        let tonk = test_state().await;
        let template = format!("{APP}\n{}", super::super::seed::home_recipe("writer-app"));
        let (key, _) = earlier_template_space(&tonk, CORE, &template).await;
        let earlier = field_attribute(&tonk, &key, "space:home", "subject")
            .await
            .expect("the home reads the subject");
        assert!(declared(&tonk, &key, &earlier).await);
        assert_eq!(referents(&tonk, &key, "tonk/space").await, ["space:home"]);

        assert!(install(&tonk, &key, CORE).await, "the space is behind");

        assert_eq!(
            referents(&tonk, &key, "tonk/space").await,
            ["space:home"],
            "the home the installer wrote is still the space's home"
        );
        let now = field_attribute(&tonk, &key, "space:home", "subject")
            .await
            .expect("the home still reads the subject");
        assert_ne!(now, earlier, "the field follows the attribute's identity");
        assert!(
            declared(&tonk, &key, &now).await,
            "the attribute the home reads is declared"
        );
        assert_eq!(
            naming(&tonk, &key, &earlier).await,
            Vec::<Triple>::new(),
            "nothing names the identity the upgrade withdrew"
        );
    }

    /// B-09: a space an agent built is upgraded from production's library to
    /// the shipped one, and must still open on the agent's home, on that
    /// upgrade and the ones after it.
    #[dialog_common::test]
    async fn upgrading_keeps_the_home_an_agent_built() {
        let tonk = test_state().await;
        let (key, _) = legacy_space(&tonk, PRODUCTION_CORE, "Garden").await;
        author(&tonk, &key, AGENT_APP).await;
        assert_eq!(referents(&tonk, &key, "tonk/space").await, ["space:home"]);

        assert!(
            install(&tonk, &key, CORE).await,
            "a space on production's library is behind the shipped one"
        );
        assert_eq!(
            referents(&tonk, &key, "tonk/space").await,
            ["space:home"],
            "the upgrade must not point an authored home back at the blank canvas"
        );

        assert!(install(&tonk, &key, &format!("{CORE}\n# the next release\n")).await);
        assert_eq!(referents(&tonk, &key, "tonk/space").await, ["space:home"]);
    }

    /// A space that never chose a home still gets the blank canvas from the
    /// default, before an upgrade and after.
    #[dialog_common::test]
    async fn a_space_without_a_home_of_its_own_opens_on_the_default() {
        let tonk = test_state().await;
        let (new, _) = new_space(&tonk, CORE, "Fresh").await;
        let (legacy, _) = legacy_space(&tonk, PRODUCTION_CORE, "Legacy").await;
        assert_eq!(referents(&tonk, &new, "tonk/space").await, ["tonk:blank"]);

        let next = format!("{CORE}\n# the next release\n");
        assert!(install(&tonk, &new, &next).await);
        assert!(install(&tonk, &legacy, CORE).await);

        assert_eq!(referents(&tonk, &new, "tonk/space").await, ["tonk:blank"]);
        assert_eq!(
            referents(&tonk, &legacy, "tonk/space").await,
            ["tonk:blank"]
        );
    }

    /// A space created before installs were complete carried its name in its
    /// first install, beside the library. An upgrade reverts everything that
    /// install asserted except the name, and a space created since carries
    /// it in the record, which no upgrade reverts.
    #[dialog_common::test]
    async fn upgrading_keeps_the_space_name() {
        let tonk = test_state().await;
        let (legacy, legacy_subject) = legacy_space(&tonk, PRODUCTION_CORE, "Garden").await;
        let (new, new_subject) = new_space(&tonk, CORE, "Orchard").await;
        let next = format!("{CORE}\n# the next release\n");

        assert!(install(&tonk, &legacy, CORE).await);
        assert!(install(&tonk, &legacy, &next).await);
        assert!(install(&tonk, &new, &next).await);

        assert_eq!(
            space_names(&tonk, &legacy, &legacy_subject).await,
            ["Garden"]
        );
        assert_eq!(space_names(&tonk, &new, &new_subject).await, ["Orchard"]);
    }

    /// The upgrade still delivers the library: what only the new one
    /// declares arrives, and what only the old one declared goes.
    #[dialog_common::test]
    async fn upgrading_installs_the_shipped_library() {
        let tonk = test_state().await;
        let (key, _) = legacy_space(&tonk, PRODUCTION_CORE, "Garden").await;
        assert!(!declares(&tonk, &key, "tonk:site", "profile-branch").await);
        assert_eq!(referents(&tonk, &key, "board").await.len(), 1);

        assert!(install(&tonk, &key, CORE).await);

        assert!(
            declares(&tonk, &key, "tonk:site", "profile-branch").await,
            "the shipped `tonk:site` concept arrives"
        );
        assert!(
            referents(&tonk, &key, "board").await.is_empty(),
            "a definition only the old library had is withdrawn"
        );
        assert!(
            !install(&tonk, &key, CORE).await,
            "an upgraded space is current"
        );
    }

    /// Release A declares `probe:thing` with fields `x` and `y` and a route.
    /// Release B changes something else. Release C renames `y` to `z` and
    /// drops the route. A concept matches only entities carrying every
    /// field it declares, so a `y` left behind makes it match nothing.
    ///
    /// Once for a space created with complete installs, and once for one
    /// created before them whose release B upgraded in one commit: B's commit
    /// recorded only what changed, and `y` is in A's.
    #[dialog_common::test]
    async fn a_definition_carried_through_a_release_is_withdrawn_by_the_next() {
        let route = "seed/route!:\n  path: \"/kept\"\n  concept: probe:thing\n";
        let first = format!("{CORE}\n{}\n{route}", probe(&["x", "y"]));
        let second = format!("{first}\n# an unrelated change\n");
        let third = format!("{CORE}\n{}", probe(&["x", "z"]));

        let tonk = test_state().await;
        let (complete, _) = new_space(&tonk, &first, "Complete").await;
        assert!(install(&tonk, &complete, &second).await);
        let (legacy, _) = legacy_space(&tonk, &first, "Legacy").await;
        replay(&tonk, &legacy, &second).await;
        assert_eq!(routes_at(&tonk, &legacy, "/kept").await, ["probe:thing"]);

        for key in [&complete, &legacy] {
            assert!(install(&tonk, key, &third).await);

            assert!(declares(&tonk, key, "probe:thing", "x").await);
            assert!(declares(&tonk, key, "probe:thing", "z").await);
            assert!(
                !declares(&tonk, key, "probe:thing", "y").await,
                "a field the library carried and then renamed is withdrawn"
            );
            assert_eq!(
                routes_at(&tonk, key, "/kept").await,
                Vec::<String>::new(),
                "a route the library carried and then dropped is withdrawn"
            );
        }
    }

    /// Installing an earlier library again is an upgrade like any other: its
    /// definitions come back, the later ones go, and what the space wrote
    /// stays.
    #[dialog_common::test]
    async fn installing_an_earlier_library_again_moves_back_to_it() {
        let first = format!("{CORE}\n{}", probe(&["x", "y"]));
        let second = format!("{CORE}\n{}", probe(&["x", "z"]));
        let tonk = test_state().await;
        let (key, subject) = new_space(&tonk, &first, "Garden").await;
        author(&tonk, &key, AGENT_APP).await;
        assert!(install(&tonk, &key, &second).await);

        assert!(
            install(&tonk, &key, &first).await,
            "the earlier library is a different seed"
        );

        assert!(declares(&tonk, &key, "probe:thing", "y").await);
        assert!(!declares(&tonk, &key, "probe:thing", "z").await);
        assert_eq!(referents(&tonk, &key, "tonk/space").await, ["space:home"]);
        assert_eq!(space_names(&tonk, &key, &subject).await, ["Garden"]);
    }

    /// A route the space writes for a path the library already routed
    /// outlives upgrades. Until the next one both routes stand, and the
    /// router does not know which is the library's; that upgrade withdraws
    /// the library's and writes no route for the path again.
    #[dialog_common::test]
    async fn a_route_the_space_writes_outlives_upgrades() {
        let tonk = test_state().await;
        let (key, _) = new_space(&tonk, &routing("library"), "Garden").await;
        assert_eq!(routes_at(&tonk, &key, "/probe").await, ["probe:library"]);

        author(
            &tonk,
            &key,
            "route!:\n  path: \"/probe\"\n  concept: probe:app\n",
        )
        .await;
        assert_eq!(
            routes_at(&tonk, &key, "/probe").await,
            ["probe:app", "probe:library"]
        );

        let next = format!("{}\n# the next release\n", routing("library"));
        assert!(install(&tonk, &key, &next).await);
        assert_eq!(
            routes_at(&tonk, &key, "/probe").await,
            ["probe:app"],
            "the upgrade writes no route where the space wrote one"
        );
        assert_eq!(
            resolved(&tonk, &key, "/probe").await.as_deref(),
            Some("probe:app")
        );

        assert!(install(&tonk, &key, &routing("moved")).await);
        assert_eq!(
            routes_at(&tonk, &key, "/probe").await,
            ["probe:app"],
            "nor when the library moves its route"
        );
    }

    /// A default the library moves reaches a space that kept the old one,
    /// however many releases left it unchanged in between. Each install's
    /// commit holds the route it wrote, so the next upgrade reverts it. A
    /// release that upgraded in one commit recorded only what changed, so
    /// the space it upgraded reverts every install it recorded instead.
    #[dialog_common::test]
    async fn a_default_route_the_library_moves_reaches_a_space_that_kept_it() {
        let tonk = test_state().await;
        let unchanged = format!("{}\n# a release that changes nothing\n", routing("first"));
        let (complete, _) = new_space(&tonk, &routing("first"), "Complete").await;
        assert!(install(&tonk, &complete, &unchanged).await);
        let (legacy, _) = legacy_space(&tonk, &routing("first"), "Legacy").await;
        replay(&tonk, &legacy, &unchanged).await;

        for key in [&complete, &legacy] {
            assert!(install(&tonk, key, &routing("moved")).await);
            assert_eq!(routes_at(&tonk, key, "/probe").await, ["probe:moved"]);
        }
    }

    /// A default name the library moves reaches a space that kept the one
    /// before, and never one that pointed the name itself, whether the
    /// library shipped it as a default or pinned it, as releases before
    /// defaults did.
    #[dialog_common::test]
    async fn a_changed_default_moves_only_where_the_space_kept_the_old_one() {
        let pinned = |entity: &str| {
            format!("{CORE}\nname!:\n  this: id:probe/home\n  entity: probe:{entity}\n")
        };
        let default = |entity: &str| {
            format!("{CORE}\nseed/name!:\n  this: id:probe/home\n  entity: probe:{entity}\n")
        };
        let choice = "name!:\n  this: id:probe/home\n  entity: probe:mine\n";

        let tonk = test_state().await;
        let (pinned_kept, _) = legacy_space(&tonk, &pinned("old"), "Pinned").await;
        let (pinned_chosen, _) = legacy_space(&tonk, &pinned("old"), "Pinned, chosen").await;
        let (default_kept, _) = new_space(&tonk, &default("old"), "Default").await;
        let (default_chosen, _) = new_space(&tonk, &default("old"), "Default, chosen").await;
        assert_eq!(
            referents(&tonk, &default_kept, "probe/home").await,
            ["probe:old"]
        );
        author(&tonk, &pinned_chosen, choice).await;
        author(&tonk, &default_chosen, choice).await;

        for key in [&pinned_kept, &pinned_chosen, &default_kept, &default_chosen] {
            assert!(install(&tonk, key, &default("new")).await);
        }

        assert_eq!(
            referents(&tonk, &pinned_kept, "probe/home").await,
            ["probe:new"]
        );
        assert_eq!(
            referents(&tonk, &pinned_chosen, "probe/home").await,
            ["probe:mine"]
        );
        assert_eq!(
            referents(&tonk, &default_kept, "probe/home").await,
            ["probe:new"]
        );
        assert_eq!(
            referents(&tonk, &default_chosen, "probe/home").await,
            ["probe:mine"]
        );
    }

    /// An app that takes over the space's `/` with its own route keeps it
    /// across releases, including the one that moves the library from the
    /// routes it pinned to the defaults it ships. Until that upgrade runs,
    /// the router still counts the pinned routes as the library's.
    #[dialog_common::test]
    async fn an_app_route_keeps_the_space_root_across_upgrades() {
        let app_root =
            "route!: &zapp/home\n  this: id:zapp/home\n  path: \"/\"\n  concept: space:home\n";
        let tonk = test_state().await;
        let (key, _) = legacy_space(&tonk, PRODUCTION_CORE, "Garden").await;
        author(&tonk, &key, &format!("{AGENT_APP}\n{app_root}")).await;
        assert_eq!(
            resolved(&tonk, &key, "/").await.as_deref(),
            Some("space:home"),
            "the app's route wins over the one the library pinned"
        );

        assert!(install(&tonk, &key, CORE).await);
        assert_eq!(
            routes_at(&tonk, &key, "/").await,
            ["space:home"],
            "the library writes no `/` of its own beside the app's"
        );

        assert!(install(&tonk, &key, &format!("{CORE}\n# the next release\n")).await);
        assert_eq!(
            resolved(&tonk, &key, "/").await.as_deref(),
            Some("space:home")
        );
    }

    /// A space created before libraries shipped routes as defaults loses the
    /// routes they pinned to fixed entities, which would otherwise read as
    /// routes the space wrote, and gets the defaults instead.
    #[dialog_common::test]
    async fn an_upgrade_withdraws_the_routes_a_library_pinned() {
        let tonk = test_state().await;
        let (key, _) = legacy_space(&tonk, PRODUCTION_CORE, "Garden").await;
        assert!(!state_of(&tonk, &key, &LEGACY_ROUTES).await.is_empty());

        assert!(install(&tonk, &key, CORE).await);

        assert!(state_of(&tonk, &key, &LEGACY_ROUTES).await.is_empty());
        assert_eq!(routes_at(&tonk, &key, "/").await, ["tonk:workspace/shell"]);
        assert_eq!(
            resolved(&tonk, &key, "/").await.as_deref(),
            Some("tonk:workspace/shell")
        );
    }

    /// Releases from before read `seed/installed` to find the install to
    /// upgrade, and a worker from one of them can run on a device until its
    /// successor takes over. It would move a space this release installed
    /// back to its own library over what the space chose since. It finds no
    /// install to upgrade on one, new or upgraded, and leaves it alone.
    #[dialog_common::test]
    async fn a_release_from_before_finds_no_install_to_upgrade() {
        let tonk = test_state().await;
        let (new, _) = new_space(&tonk, CORE, "Fresh").await;
        let (upgraded, _) = legacy_space(&tonk, PRODUCTION_CORE, "Upgraded").await;
        assert!(install(&tonk, &upgraded, CORE).await);

        for key in [&new, &upgraded] {
            assert!(running(&tonk, key).await.complete);
            assert_eq!(legacy_records(&tonk, key).await, 0);
        }
    }

    /// A record a release from before wrote beside a complete one means the
    /// space was installed, at least in part, the way those releases did:
    /// the next upgrade reverts every install it recorded and leaves one
    /// complete record.
    #[dialog_common::test]
    async fn a_record_from_before_beside_a_complete_one_reverts_every_install() {
        let tonk = test_state().await;
        let (key, _) = new_space(&tonk, CORE, "Garden").await;
        let current = running(&tonk, &key).await;
        author(
            &tonk,
            &key,
            &format!(
                "seed/installed!:\n  this: {}\n  prior: {SEED_NONE}\n  version: \"{}\"\n",
                current.seed, current.version
            ),
        )
        .await;
        assert!(!running(&tonk, &key).await.complete);

        let next = format!("{CORE}\n# the next release\n");
        assert!(install(&tonk, &key, &next).await);

        assert!(running(&tonk, &key).await.complete);
        assert_eq!(legacy_records(&tonk, &key).await, 0);
        assert_eq!(
            missing_from_install(&tonk, &key, &next).await,
            Vec::<Triple>::new()
        );
    }

    /// The notebook component, as a space installs it from the palette.
    const NOTEBOOK_SOURCE: &str = "/library/notebook.yaml";

    /// Whether the branch holds `claim` now.
    async fn holds(tonk: &TonkState, key: &str, claim: &Triple) -> bool {
        use dialog_corpus::Selector;
        use futures_util::StreamExt as _;

        let (the, of, is) = claim;
        let session = content(tonk, key).await;
        let stream = session
            .handle()
            .claims()
            .select(
                Selector::new()
                    .of(of.parse().expect("an entity"))
                    .the(the.parse().expect("an attribute")),
            )
            .perform(&tonk.operator)
            .await
            .expect("the claims read");
        tokio::pin!(stream);
        while let Some(found) = stream.next().await {
            let found = found.expect("a claim").to_owned().expect("a claim");
            if &format!("{:?}", found.is) == is {
                return true;
            }
        }
        false
    }

    /// What one recorded install asserted.
    async fn install_claims(
        tonk: &TonkState,
        key: &str,
        seed: &InstalledSeed,
    ) -> std::collections::HashSet<Triple> {
        assertions_at_version(tonk, &content(tonk, key).await, &seed.version)
            .await
            .expect("the install's history reads")
            .iter()
            .map(claim_identity)
            .collect()
    }

    async fn component(tonk: &TonkState, key: &str, source: &str) -> Option<InstalledSeed> {
        read_installed_seed_in(tonk, &content(tonk, key).await, lineage(source))
            .await
            .expect("the seed records read")
    }

    /// A component installs beside the space's seed, recorded as an install
    /// of its own: the seed's record stays, installing it again does
    /// nothing, and a mount finds both current.
    #[dialog_common::test]
    async fn a_component_installs_beside_the_seed() {
        let tonk = test_state().await;
        let (key, _) = new_space(&tonk, CORE, "Garden").await;
        let seed = running(&tonk, &key).await;

        assert!(
            install_component(&tonk, &key, CONTENT_BRANCH, NOTEBOOK_SOURCE)
                .await
                .expect("the component installs"),
            "a first install installs"
        );
        let notebook = component(&tonk, &key, NOTEBOOK_SOURCE)
            .await
            .expect("the component's install is recorded");
        assert_eq!(notebook.source, NOTEBOOK_SOURCE);
        assert!(notebook.complete);

        let still = running(&tonk, &key).await;
        assert_eq!(still.seed, seed.seed, "the seed's record stays");
        assert_eq!(still.source, STANDARD_LIBRARY_URL);

        assert!(
            !install_component(&tonk, &key, CONTENT_BRANCH, NOTEBOOK_SOURCE)
                .await
                .expect("installing again reads"),
            "an installed, current component is left alone"
        );
        // What a mount runs: the seed against its shipped document, then
        // every component. (`upgrade_seed` fetches the seed's own, which
        // only a service worker can.)
        let session = content(&tonk, &key).await;
        assert!(
            !install_seed(&tonk, &key, &session, still, CORE.to_owned())
                .await
                .expect("the seed's upgrade runs"),
            "a mount finds the seed current"
        );
        assert!(
            !upgrade_components(&tonk, &key, &session)
                .await
                .expect("the components' upgrade runs"),
            "a mount finds the component current"
        );
    }

    /// The notebook component written in the dialog notation.
    const NOTEBOOK_NOTATION_SOURCE: &str = "/library/notebook.clj";

    /// What one space's notebook reads as after a step, with every block
    /// entity spelled as its block's source: the two spaces derive a
    /// block's entity from a command each names by its own concept, so
    /// entities are compared by what they stand for.
    #[derive(Debug, PartialEq)]
    struct NotebookReading {
        /// `notebook/named`: every title the notebook holds.
        titles: Vec<String>,
        /// `notebook`'s block collection, in key order: key and block.
        order: Vec<(String, String)>,
        /// `notebook/blocks`, in key order: key and block.
        entries: Vec<(String, String)>,
        /// `notebook/block` of the notebook, by source: its source.
        blocks: Vec<String>,
        /// `block/position` of the notebook's blocks and the edge, in
        /// position order: block and position.
        positions: Vec<(String, String)>,
        /// `block/chain` of the notebook's blocks, sorted: block and next.
        chains: Vec<(String, String)>,
    }

    async fn read_rows(
        tonk: &TonkState,
        key: &str,
        query: &str,
    ) -> Vec<std::collections::BTreeMap<String, serde_json::Value>> {
        let response = super::super::evaluate::evaluate_body(
            tonk,
            key,
            CONTENT_BRANCH,
            query.to_owned(),
            false,
        )
        .await
        .unwrap_or_else(|error| panic!("{query} reads: {error}"));
        response
            .matches_after
            .first()
            .map(|block| {
                block
                    .results
                    .iter()
                    .map(|result| {
                        let mut fields = result.fields.clone();
                        fields.insert(
                            "this".to_owned(),
                            serde_json::Value::String(result.this.clone()),
                        );
                        fields
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    fn text(row: &std::collections::BTreeMap<String, serde_json::Value>, field: &str) -> String {
        match row.get(field) {
            Some(serde_json::Value::String(text)) => text.clone(),
            Some(other) => other.to_string(),
            None => String::from("(absent)"),
        }
    }

    /// The notebook `notebook` names, read in `key` as the notebook's own
    /// tests read it, and the block entities by source.
    async fn read_notebook(
        tonk: &TonkState,
        key: &str,
        notebook: &str,
    ) -> (NotebookReading, std::collections::BTreeMap<String, String>) {
        let block_rows = read_rows(
            tonk,
            key,
            &format!("notebook/block:\n  this: ?this\n  notebook: {notebook}\n  source: ?source\n"),
        )
        .await;
        let by_entity: std::collections::BTreeMap<String, String> = block_rows
            .iter()
            .map(|row| (text(row, "this"), text(row, "source")))
            .collect();
        let name = |entity: &str| {
            by_entity
                .get(entity)
                .map(|source| format!("block {source:?}"))
                .unwrap_or_else(|| entity.to_owned())
        };
        let collection = |rows: &[std::collections::BTreeMap<String, serde_json::Value>]| {
            let mut out: Vec<(String, String)> = rows
                .iter()
                .filter_map(|row| row.get("block")?.as_object().cloned())
                .flat_map(|entries| entries.into_iter())
                .map(|(at, block)| (at, name(block.as_str().unwrap_or_default())))
                .collect();
            out.sort();
            out
        };
        let mut titles: Vec<String> = read_rows(
            tonk,
            key,
            &format!("notebook/named:\n  this: {notebook}\n  title: ?title\n"),
        )
        .await
        .iter()
        .map(|row| text(row, "title"))
        .collect();
        titles.sort();
        let order = collection(
            &read_rows(
                tonk,
                key,
                &format!("notebook:\n  this: {notebook}\n  block: {{?key: ?block}}\n"),
            )
            .await,
        );
        let entries = collection(
            &read_rows(
                tonk,
                key,
                &format!("notebook/blocks:\n  this: {notebook}\n  block: {{?key: ?block}}\n"),
            )
            .await,
        );
        let mut blocks: Vec<String> = by_entity.values().cloned().collect();
        blocks.sort();
        let ours = |entity: &str| by_entity.contains_key(entity) || entity == "tonk:notebook/edge";
        let mut positions: Vec<(String, String)> =
            read_rows(tonk, key, "block/position:\n  this: ?this\n  at: ?at\n")
                .await
                .iter()
                .filter(|row| ours(&text(row, "this")))
                .map(|row| (text(row, "at"), name(&text(row, "this"))))
                .collect();
        positions.sort();
        let positions = positions.into_iter().map(|(at, b)| (b, at)).collect();
        let mut chains: Vec<(String, String)> =
            read_rows(tonk, key, "block/chain:\n  this: ?this\n  next: ?next\n")
                .await
                .iter()
                .filter(|row| ours(&text(row, "this")))
                .map(|row| (name(&text(row, "this")), name(&text(row, "next"))))
                .collect();
        chains.sort();
        let entities = by_entity
            .into_iter()
            .map(|(entity, source)| (source, entity))
            .collect();
        (
            NotebookReading {
                titles,
                order,
                entries,
                blocks,
                positions,
                chains,
            },
            entities,
        )
    }

    impl NotebookReading {
        /// The reading with each position key spelled as its rank among
        /// the keys read. `dialog/position` biases a key by its block's
        /// entity, and the two spaces derive a block's entity from
        /// commands named by different concepts, so the same order is
        /// spelled with different keys.
        fn ranked(&self) -> NotebookReading {
            let mut keys: Vec<&String> = self
                .order
                .iter()
                .chain(&self.entries)
                .map(|(at, _)| at)
                .chain(self.positions.iter().map(|(_, at)| at))
                .collect();
            keys.sort();
            keys.dedup();
            let rank = |at: &String| match keys.iter().position(|key| *key == at) {
                Some(rank) => format!("#{rank}"),
                None => at.clone(),
            };
            NotebookReading {
                titles: self.titles.clone(),
                order: self
                    .order
                    .iter()
                    .map(|(at, b)| (rank(at), b.clone()))
                    .collect(),
                entries: self
                    .entries
                    .iter()
                    .map(|(at, b)| (rank(at), b.clone()))
                    .collect(),
                blocks: self.blocks.clone(),
                positions: self
                    .positions
                    .iter()
                    .map(|(b, at)| (b.clone(), rank(at)))
                    .collect(),
                chains: self.chains.clone(),
            }
        }
    }

    /// The keys a block is stored under in `notebook`'s sequence.
    fn keys_of(reading: &NotebookReading, source: &str) -> Vec<String> {
        let block = format!("block {source:?}");
        reading
            .order
            .iter()
            .filter(|(_, b)| *b == block)
            .map(|(at, _)| at.clone())
            .collect()
    }

    /// The notebook's page, written in the notation, kept current in a
    /// real space by the notation's driver: the notebook installed from
    /// `notebook.clj` through the worker's install path, its page
    /// (`notebook/ui` of `notebook-views.clj`) watched on the space's
    /// content branch, and a retitle posted through the worker's own
    /// `/evaluate` path arriving as one attribute patch. Run at 10, 100
    /// and 1000 blocks, it prints what each step cost.
    ///
    /// The measure is wall time around each call, in the profile the
    /// test runs in, with the space kept in memory. A page holds the
    /// first poll's tree; a change costs the command's evaluation (the
    /// commit, tonk's work) and the poll that follows it (the view's).
    #[dialog_common::test]
    async fn a_notation_page_is_kept_current_by_the_driver() {
        use tonk_analyzer::notation::live::{View, ViewPatch};

        const NOTEBOOK: &str = "notebook:probe";
        let core = embedded_standard_library("/library/core.clj").expect("core.clj");
        let notebook = embedded_standard_library("/library/notebook.clj").expect("notebook.clj");
        let views =
            embedded_standard_library("/library/notebook-views.clj").expect("notebook-views.clj");
        let started = web_time::Instant::now();
        let view = View::compile(&[&core, &notebook, &views], "(notebook/ui ?n is: ?ui)")
            .expect("the notebook's page compiles");
        println!("compile notebook/ui: {:?}", started.elapsed());

        let sizes: Vec<usize> = std::env::var("TONK_NOTATION_SIZES")
            .ok()
            .map(|sizes| {
                sizes
                    .split(',')
                    .filter_map(|size| size.parse().ok())
                    .collect()
            })
            .unwrap_or_else(|| vec![10, 100, 1000]);
        for blocks in sizes {
            let tonk = test_state().await;
            let (key, _) = new_space(&tonk, CORE, "Notation page").await;
            assert!(
                install_component(&tonk, &key, CONTENT_BRANCH, NOTEBOOK_NOTATION_SOURCE)
                    .await
                    .expect("the notebook installs from the notation"),
                "a first install installs"
            );
            // The notebook written as facts, each block's entry under a
            // key of its own, in one commit. Creating it through the
            // notebook's commands (`create_notation`, one `block/insert` a
            // block) does not commit at 1000 blocks: the position each
            // insert derives from its neighbour chains past the commit's
            // fixpoint, "did not converge after 1001 rounds".
            let entries = (1..=blocks)
                .map(|at| format!("N{at:05}V: id:probe/{at}"))
                .collect::<Vec<_>>()
                .join(", ");
            let mut document = format!(
                "notebook/named!:\n  this: {NOTEBOOK}\n  title: \"Plan\"\n\n\
                 notebook/blocks!:\n  this: {NOTEBOOK}\n  block: {{{entries}}}\n\n"
            );
            for at in 1..=blocks {
                document.push_str(&format!(
                    "notebook/block!:\n  this: id:probe/{at}\n  notebook: {NOTEBOOK}\n  source: \"item {at}\"\n\n"
                ));
            }
            let started = web_time::Instant::now();
            author(&tonk, &key, &document).await;
            let created = started.elapsed();

            let session = tonk
                .reactor
                .repository(&key)
                .branch(CONTENT_BRANCH)
                .acquire(&tonk.operator)
                .await
                .expect("the content branch opens");
            let entity: dialog_corpus::Entity = NOTEBOOK.parse().expect("an entity");
            let mut page = view
                .watch(session.handle(), Some(entity))
                .expect("the page is watched");

            let started = web_time::Instant::now();
            let first = page.poll(&tonk.operator).await.expect("the first poll");
            let rendered = started.elapsed();
            assert_eq!(first.len(), 1, "the first poll inserts the page whole");
            let html = page.html();
            assert!(html.contains(r#"title="Plan""#), "{html}");
            assert_eq!(
                html.matches(r#"class="notebook-block-row""#).count(),
                blocks,
                "a row for each block"
            );
            assert_eq!(
                html.matches(r#"class="notebook-order__item""#).count(),
                blocks,
                "an order item for each block"
            );

            let started = web_time::Instant::now();
            assert!(
                page.poll(&tonk.operator)
                    .await
                    .expect("a quiet poll")
                    .is_empty(),
                "nothing moved, nothing patched"
            );
            let quiet = started.elapsed();
            let before = page.recomputes();

            let started = web_time::Instant::now();
            author(
                &tonk,
                &key,
                &format!("notebook/retitle!:\n  subject: {NOTEBOOK}\n  title: \"Shopping\"\n"),
            )
            .await;
            let command = started.elapsed();
            let started = web_time::Instant::now();
            let patches = page.poll(&tonk.operator).await.expect("the poll after");
            let changed = started.elapsed();
            assert!(
                patches.iter().any(|patch| matches!(
                    patch,
                    ViewPatch::SetAttribute { name, value, .. }
                        if name == "title" && value == "Shopping"
                )),
                "the retitle is an attribute patch: {patches:?}"
            );
            assert!(page.html().contains(r#"title="Shopping""#));
            assert_eq!(
                page.html(),
                page.maintained_html(),
                "the patches make the tree"
            );
            let retitled = page.recomputes();
            let retitle_delivered = page.delivered();

            // One item changes: the middle block's source is edited.
            let rows = read_rows(
                &tonk,
                &key,
                &format!(
                    "notebook/block:\n  this: ?this\n  notebook: {NOTEBOOK}\n  source: \"item {}\"\n",
                    blocks / 2 + 1
                ),
            )
            .await;
            let block = text(&rows[0], "this");
            let started = web_time::Instant::now();
            author(
                &tonk,
                &key,
                &format!(
                    "block/edit!:\n  subject: {block}\n  notebook: {NOTEBOOK}\n  source: \"edited\"\n"
                ),
            )
            .await;
            let edit_command = started.elapsed();
            let started = web_time::Instant::now();
            let edited = page
                .poll(&tonk.operator)
                .await
                .expect("the poll after the edit");
            let edit_changed = started.elapsed();
            assert!(
                edited.iter().any(|patch| matches!(
                    patch,
                    ViewPatch::SetAttribute { name, value, .. }
                        if name == "data-source" && value == "edited"
                )),
                "the edit is an attribute patch: {edited:?}"
            );
            assert_eq!(
                page.html(),
                page.maintained_html(),
                "the patches make the tree"
            );
            println!(
                "blocks {blocks}: edit command {edit_command:?}, poll after {edit_changed:?}, \
                 {} patches, rows delivered {:?}, recomputes {retitled:?} -> {:?}",
                edited.len(),
                page.delivered(),
                page.recomputes(),
            );
            println!(
                "blocks {blocks}: create {created:?}, first poll {rendered:?} ({} bytes), \
                 quiet poll {quiet:?}, retitle command {command:?}, poll after {changed:?}, \
                 {} patches {:?}, rows delivered {:?}, recomputes {:?} -> {:?}",
                html.len(),
                patches.len(),
                patches
                    .iter()
                    .map(|patch| match patch {
                        ViewPatch::Insert { .. } => "insert",
                        ViewPatch::Remove { .. } => "remove",
                        ViewPatch::SetText { .. } => "text",
                        ViewPatch::SetAttribute { .. } => "attribute",
                        ViewPatch::SetEvent { .. } => "event",
                    })
                    .collect::<Vec<_>>(),
                retitle_delivered,
                before,
                retitled,
            );
        }
    }

    /// The same commands in, the same facts out: two spaces on YAML core,
    /// one with the notebook installed from `notebook.yaml`, one from the
    /// notation sketch, run one script, and after every step read their
    /// notebooks the way the notebook's own tests read one.
    ///
    #[dialog_common::test]
    async fn a_notebook_installed_from_the_notation_reads_as_from_yaml() {
        const NOTEBOOK: &str = "notebook:probe";
        let tonk = test_state().await;
        let mut spaces = Vec::new();
        for (name, source) in [
            ("From YAML", NOTEBOOK_SOURCE),
            ("From notation", NOTEBOOK_NOTATION_SOURCE),
        ] {
            let (key, _) = new_space(&tonk, CORE, name).await;
            assert!(
                install_component(&tonk, &key, CONTENT_BRANCH, source)
                    .await
                    .unwrap_or_else(|error| panic!("{source} installs: {error}")),
                "{source}: a first install installs"
            );
            let installed = component(&tonk, &key, source)
                .await
                .unwrap_or_else(|| panic!("{source}: the install is recorded"));
            assert!(installed.complete);
            spaces.push(key);
        }

        // Each step is a document per space, written from what that space
        // read after the step before.
        type Step = fn(&NotebookReading, &std::collections::BTreeMap<String, String>) -> String;
        let steps: Vec<(&str, Step)> = vec![
            ("create", |_, _| {
                tonk_inspector::notation::create_notation(
                    "notebook:probe",
                    "Groceries",
                    "# Groceries\n\nmilk\n\neggs",
                )
                .expect("the create notation builds")
            }),
            ("insert", |_, blocks| {
                format!(
                    "block/insert!:\n  this: ?b0\n  notebook: notebook:probe\n  source: \"bread\"\n  next: case:none\n  prev: {}\n",
                    blocks["eggs"]
                )
            }),
            ("edit", |_, blocks| {
                format!(
                    "block/edit!:\n  subject: {}\n  notebook: notebook:probe\n  source: \"oat milk\"\n",
                    blocks["milk"]
                )
            }),
            ("move", |reading, blocks| {
                // Bread moves between the heading and the milk: a key after
                // the heading's that sorts before the milk's.
                let heading = keys_of(reading, "# Groceries");
                let from = keys_of(reading, "bread");
                format!(
                    "block/move!:\n  subject: {}\n  notebook: notebook:probe\n  from: {:?}\n  key: {:?}\n",
                    blocks["bread"],
                    from.first().cloned().unwrap_or_default(),
                    format!("{}V", heading.first().cloned().unwrap_or_default()),
                )
            }),
            ("remove", |reading, blocks| {
                format!(
                    "block/remove!:\n  subject: {}\n  notebook: notebook:probe\n  key: {:?}\n",
                    blocks["eggs"],
                    keys_of(reading, "eggs")
                        .first()
                        .cloned()
                        .unwrap_or_default(),
                )
            }),
            ("retitle", |_, _| {
                "notebook/retitle!:\n  subject: notebook:probe\n  title: \"Shopping\"\n".to_owned()
            }),
        ];

        let mut readings = Vec::new();
        for key in &spaces {
            readings.push(read_notebook(&tonk, key, NOTEBOOK).await);
        }
        let mut differing = Vec::new();
        for (step, document) in &steps {
            for (at, key) in spaces.iter().enumerate() {
                let (reading, blocks) = &readings[at];
                let written = document(reading, blocks);
                author(&tonk, key, &written).await;
            }
            for (at, key) in spaces.iter().enumerate() {
                readings[at] = read_notebook(&tonk, key, NOTEBOOK).await;
            }
            let (yaml, notation) = (&readings[0].0, &readings[1].0);
            println!("## {step}\n### from YAML\n{yaml:?}\n### from the notation\n{notation:?}");
            if yaml.ranked() != notation.ranked() {
                differing.push(*step);
            }
        }
        println!("## steps that read differently: {differing:?}");

        // The notebook's views, rendered headless as the outline renders
        // them, in each space.
        let mut outlines = Vec::new();
        for key in &spaces {
            let backend = Headless {
                tonk: &tonk,
                key: key.clone(),
            };
            let mut lines = Vec::new();
            for route in [
                "notebook:probe@notebook",
                "notebook",
                "notebook/block",
                "notebook/index-route",
                "tonk:notebook/index-route",
                "notebook:probe@notebook/route",
                "notebook:probe@tonk:notebook/route",
            ] {
                let route = tonk_render::RenderRoute::parse(route).expect("a route");
                match tonk_render::outline(&backend, &route).await {
                    Ok(outline) => summarize(&outline, 0, &mut lines),
                    Err(error) => lines.push(format!("{route}: fails: {error}")),
                }
            }
            outlines.push(lines);
        }
        println!(
            "## views\n### from YAML\n{}\n### from the notation\n{}",
            outlines[0].join("\n"),
            outlines[1].join("\n")
        );
        assert_eq!(differing, Vec::<&str>::new());

        // The notation's views are queries, which this revision of the
        // notation does not store on the branch: they are kept current by
        // `tonk_analyzer::notation::live` from the library's text
        // (`a_notation_page_is_kept_current_by_the_driver`), so the outline,
        // which reads tonk's stored views, finds none in the notation's
        // space. Every view resolves in the YAML's.
        assert!(
            outlines[0]
                .iter()
                .all(|line| !line.contains("no view found")),
            "{outlines:?}"
        );
        assert!(
            outlines[1]
                .iter()
                .any(|line| line.contains("no view found for model `notebook`")),
            "{outlines:?}"
        );
    }

    /// One space's content branch, as the outline reads it.
    struct Headless<'a> {
        tonk: &'a TonkState,
        key: String,
    }

    #[async_trait::async_trait(?Send)]
    impl tonk_render::QueryBackend for Headless<'_> {
        async fn query(
            &self,
            query: dialog_query::ConceptQuery,
        ) -> Result<Vec<tonk_schema::conclusion::Conclusion>, tonk_render::RenderError> {
            self.tonk
                .reactor
                .repository(&self.key)
                .branch(CONTENT_BRANCH)
                .query(query)
                .perform(&self.tonk.operator)
                .await
                .map_err(|error| tonk_render::RenderError::Query(error.to_string()))
        }
    }

    /// An outline as lines, without the concept entities, which the two
    /// spaces derive differently.
    fn summarize(outline: &tonk_render::Outline, depth: usize, lines: &mut Vec<String>) {
        lines.push(format!(
            "{}{} entity={:?} name={:?} view={:?} resolved={} records={} items={} error={:?}",
            "  ".repeat(depth),
            outline.model,
            outline.entity,
            outline.name,
            outline.view,
            outline.concept.is_some(),
            outline.records,
            outline.items.len(),
            outline.error,
        ));
        for child in &outline.children {
            summarize(child, depth + 1, lines);
        }
    }

    /// An attribute two libraries can each declare, word for word, under
    /// names of their own (one document names a thing once).
    fn shared_attribute(name: &str) -> String {
        format!(
            r#"
attribute!: &{name}
  description: "Declared by more than one library."
  the: xyz.example.probe/shared
  as: text
"#
        )
    }

    /// Updating a component reverts what its last version asserted, and
    /// leaves what the seed declares too.
    #[dialog_common::test]
    async fn updating_a_component_keeps_what_the_seed_also_declares() {
        let tonk = test_state().await;
        let seed_library = format!("{CORE}\n{}", shared_attribute("probe/in-seed"));
        let (key, _) = new_space(&tonk, &seed_library, "Garden").await;
        let first = format!(
            "{}\n{}",
            shared_attribute("probe/in-component"),
            r#"
attribute!: &probe/first
  description: "The first version's own."
  the: xyz.example.probe/first
  as: text
"#
        );
        install_fresh_from(&tonk, &key, CONTENT_BRANCH, NOTEBOOK_SOURCE, &first, &[])
            .await
            .expect("the component installs");
        let installed = component(&tonk, &key, NOTEBOOK_SOURCE)
            .await
            .expect("the component is installed");
        let in_seed = durable_claims(&shared_attribute("a")).await;
        let shared: Vec<Triple> = durable_claims(&shared_attribute("b"))
            .await
            .intersection(&in_seed)
            .cloned()
            .collect();
        assert!(!shared.is_empty());
        let only_first: Vec<Triple> = install_claims(&tonk, &key, &installed)
            .await
            .into_iter()
            .filter(|claim| claim.0.contains("probe") || claim.2.contains("probe"))
            .filter(|claim| !shared.contains(claim))
            .collect();
        assert!(!only_first.is_empty());

        let next = r#"
attribute!: &probe/next
  description: "The next version's own."
  the: xyz.example.probe/next
  as: text
"#;
        let session = content(&tonk, &key).await;
        assert!(
            install_seed(&tonk, &key, &session, installed, next.to_owned())
                .await
                .expect("the update commits")
        );
        for claim in &shared {
            assert!(
                holds(&tonk, &key, claim).await,
                "the seed's {claim:?} stays"
            );
        }
        for claim in &only_first {
            assert!(
                !holds(&tonk, &key, claim).await,
                "the old version's {claim:?} goes"
            );
        }
    }

    /// Upgrading the seed leaves every claim an installed component declares.
    /// The component's own install did not record what the seed had put on
    /// the branch first, so the upgrade reads the component's document to
    /// know what it still relies on.
    #[dialog_common::test]
    async fn upgrading_the_seed_keeps_what_a_component_declares() {
        let tonk = test_state().await;
        let seed_library = format!("{CORE}\n{}", shared_attribute("probe/in-seed"));
        let (key, _) = new_space(&tonk, &seed_library, "Garden").await;
        assert!(
            install_component(&tonk, &key, CONTENT_BRANCH, NOTEBOOK_SOURCE)
                .await
                .expect("the component installs")
        );
        let shipped = fetch_library_document(NOTEBOOK_SOURCE)
            .await
            .expect("the component is shipped");
        assert!(
            install(&tonk, &key, CORE).await,
            "the seed moves to plain core"
        );
        let declared = install_claims_for(&tonk, NOTEBOOK_SOURCE, &shipped)
            .await
            .expect("the component analyzes");
        // Where core says something else of the same thing (a description
        // of an attribute both declare), the library installed last says
        // it: those are contested, not lost.
        let core = fetch_library_document(STANDARD_LIBRARY_URL)
            .await
            .expect("core is shipped");
        let core_says: std::collections::HashMap<(String, String), String> =
            install_claims_for(&tonk, STANDARD_LIBRARY_URL, &core)
                .await
                .expect("core analyzes")
                .durable
                .iter()
                .map(claim_identity)
                .map(|(the, of, is)| ((the, of), is))
                .collect();
        let mut missing = Vec::new();
        for claim in declared.durable.iter().map(claim_identity) {
            let contested = claim.0 == "db.meta/description"
                && core_says
                    .get(&(claim.0.clone(), claim.1.clone()))
                    .is_some_and(|is| *is != claim.2);
            if !contested && !holds(&tonk, &key, &claim).await {
                missing.push(claim);
            }
        }
        assert!(
            missing.is_empty(),
            "the component lost {} claims: {:?}",
            missing.len(),
            missing.iter().take(5).collect::<Vec<_>>()
        );
    }

    /// The notebook component as it shipped before it pinned its route
    /// models: each one's identity derived from its fields.
    fn unpinned_notebook(shipped: &str) -> String {
        let earlier = shipped
            .replace(
                "concept!: &notebook/index-route\n  this: tonk:notebook/index-route\n",
                "concept!: &notebook/index-route\n",
            )
            .replace(
                "concept!: &notebook/route\n  this: tonk:notebook/route\n",
                "concept!: &notebook/route\n",
            )
            .replace("tonk:notebook/index-route", "notebook/index-route")
            .replace("tonk:notebook/route", "notebook/route");
        assert_ne!(
            earlier, shipped,
            "the shipped notebook pins its route models"
        );
        earlier
    }

    /// Every route on the branch, as `(path, concept)`.
    async fn routes(tonk: &TonkState, key: &str) -> Vec<(String, String)> {
        use dialog_query::{Output as _, Query, Term};
        let mut routes: Vec<(String, String)> = content(tonk, key)
            .await
            .handle()
            .query()
            .select(Query::<tonk_schema::Route> {
                this: Term::var("this"),
                path: Term::var("path"),
                concept: Term::var("concept"),
            })
            .perform(&tonk.operator)
            .try_vec()
            .await
            .expect("the routes read")
            .into_iter()
            .map(|route| (route.path.0, route.concept.0.to_string()))
            .collect();
        routes.sort();
        routes
    }

    /// Every claim about `entity`, as `(attribute, value)`.
    async fn about(tonk: &TonkState, key: &str, entity: &str) -> Vec<(String, String)> {
        use dialog_corpus::Selector;
        use futures_util::StreamExt as _;

        let session = content(tonk, key).await;
        let stream = session
            .handle()
            .claims()
            .select(Selector::new().of(entity.parse().expect("an entity")))
            .perform(&tonk.operator)
            .await
            .expect("the claims read");
        tokio::pin!(stream);
        let mut claims = Vec::new();
        while let Some(found) = stream.next().await {
            let found = found.expect("a claim").to_owned().expect("a claim");
            claims.push((found.the.to_string(), format!("{:?}", found.is)));
        }
        claims
    }

    /// A space that installed the notebook while its route models were
    /// unpinned moves both pages to the pinned models on its next mount:
    /// the routes name the pinned concepts, their views move with them,
    /// and nothing of the library is left on the derived identities.
    #[dialog_common::test]
    async fn pinning_the_notebook_route_models_moves_their_pages() {
        let tonk = test_state().await;
        let (key, _) = new_space(&tonk, CORE, "Garden").await;
        let shipped = fetch_library_document(NOTEBOOK_SOURCE)
            .await
            .expect("the component is shipped");
        let earlier = unpinned_notebook(&shipped);
        install_fresh_from(&tonk, &key, CONTENT_BRANCH, NOTEBOOK_SOURCE, &earlier, &[])
            .await
            .expect("the earlier component installs");

        let notebook = |routes: &[(String, String)], path: &str| -> Vec<String> {
            routes
                .iter()
                .filter(|(at, _)| at == path)
                .map(|(_, concept)| concept.clone())
                .collect()
        };
        let before = routes(&tonk, &key).await;
        let derived: Vec<String> = ["/notebook", "/notebook/{*entity}"]
            .iter()
            .map(|path| {
                let concepts = notebook(&before, path);
                assert_eq!(concepts.len(), 1, "one route claims {path}: {concepts:?}");
                concepts[0].clone()
            })
            .collect();
        for concept in &derived {
            assert!(
                !concept.starts_with("tonk:"),
                "the earlier route model is unpinned: {concept}"
            );
        }

        let session = content(&tonk, &key).await;
        assert!(
            upgrade_components(&tonk, &key, &session)
                .await
                .expect("the components' upgrade runs"),
            "the mount moves the notebook to the shipped version"
        );

        let after = routes(&tonk, &key).await;
        assert_eq!(
            notebook(&after, "/notebook"),
            vec!["tonk:notebook/index-route".to_owned()]
        );
        assert_eq!(
            notebook(&after, "/notebook/{*entity}"),
            vec!["tonk:notebook/route".to_owned()]
        );
        for pinned in ["tonk:notebook/index-route", "tonk:notebook/route"] {
            let claims = about(&tonk, &key, pinned).await;
            assert!(
                claims
                    .iter()
                    .any(|(the, _)| the.starts_with("xyz.tonk.view/")),
                "{pinned} carries its page's view: {claims:?}"
            );
        }
        for concept in &derived {
            assert_eq!(
                about(&tonk, &key, concept).await,
                Vec::new(),
                "nothing of the library is left on {concept}"
            );
        }
    }

    /// The probe library in YAML, and its port to the notation (see the
    /// fixtures' own notes): the same identities, less `probe/legacy`.
    const PROBE_SOURCE: &str = "/library/probe.yaml";
    const PROBE_NOTATION_SOURCE: &str = "/library/probe.clj";

    /// Successors that move the notebook component to its notation port.
    const NOTEBOOK_TO_NOTATION: super::super::library::Successors =
        super::super::library::Successors(&[("/library/notebook.yaml", "/library/notebook.clj")]);

    /// Successors that move the probe library to its notation port.
    const PROBE_TO_NOTATION: super::super::library::Successors =
        super::super::library::Successors(&[(PROBE_SOURCE, PROBE_NOTATION_SOURCE)]);

    /// Every live claim of `attribute`, on any entity.
    async fn live_of(
        tonk: &TonkState,
        session: &crate::reactor::BranchSession,
        attribute: &str,
    ) -> std::collections::HashSet<Triple> {
        use dialog_corpus::Selector;
        use futures_util::StreamExt as _;

        let stream = session
            .handle()
            .claims()
            .select(Selector::new().the(attribute.parse().expect("an attribute")))
            .perform(&tonk.operator)
            .await
            .expect("the claims read");
        tokio::pin!(stream);
        let mut claims = std::collections::HashSet::new();
        while let Some(found) = stream.next().await {
            let found = found.expect("a claim").to_owned().expect("a claim");
            claims.insert((
                found.the.to_string(),
                found.of.to_string(),
                format!("{:?}", found.is),
            ));
        }
        claims
    }

    /// The live rules on a branch: each rule entity, with the head it
    /// concludes (`dialog.rule/derives` or `dialog.rule/induces`).
    async fn live_rules(
        tonk: &TonkState,
        session: &crate::reactor::BranchSession,
    ) -> std::collections::BTreeSet<(String, String)> {
        let mut rules = std::collections::BTreeSet::new();
        for attribute in ["dialog.rule/derives", "dialog.rule/induces"] {
            for (_, rule, head) in live_of(tonk, session, attribute).await {
                rules.insert((rule, head));
            }
        }
        rules
    }

    /// The install records of one lineage, live on the branch.
    async fn lineage_records(
        tonk: &TonkState,
        session: &crate::reactor::BranchSession,
        source: &str,
    ) -> Vec<InstalledSeed> {
        installed_seeds(tonk, session)
            .await
            .expect("the seed records read")
            .into_iter()
            .filter(|seed| lineage(&seed.source) == lineage(source))
            .collect()
    }

    /// What `source` installs, as triples.
    async fn declared_claims(tonk: &TonkState, source: &str) -> std::collections::HashSet<Triple> {
        let library = fetch_library_document(source)
            .await
            .unwrap_or_else(|error| panic!("{source} ships: {error}"));
        install_claims_for(tonk, source, &library)
            .await
            .unwrap_or_else(|error| panic!("{source} lowers: {error}"))
            .durable
            .iter()
            .map(claim_identity)
            .collect()
    }

    /// The YAML and the notation spellings of one document are one lineage;
    /// the main seed's and the profile's spellings stay in theirs, and two
    /// components never share one.
    #[dialog_common::test]
    fn the_two_spellings_of_a_document_are_one_lineage() {
        assert_eq!(
            lineage("/library/notebook.yaml"),
            lineage("/library/notebook.clj")
        );
        assert_ne!(
            lineage("/library/notebook.yaml"),
            lineage("/library/issue.yaml")
        );
        assert_ne!(
            lineage("/library/notebook.clj"),
            lineage("/library/issue.clj")
        );
        assert_eq!(lineage("/library/core.yaml"), "main");
        assert_eq!(lineage("/library/core.clj"), "main");
        assert_eq!(lineage("/library/probe.clj"), "main");
        assert_eq!(
            lineage("/library/language/rust.yaml"),
            lineage("/library/language/rust.clj")
        );
        let library = super::super::library::document;
        assert_eq!(
            library("/library/profile.yaml"),
            library("/library/profile.clj")
        );
        assert_ne!(
            library("/library/profile.yaml"),
            library("/library/core.yaml")
        );
    }

    /// A successor is followed to its end, a source without one is itself,
    /// and a cycle in the table ends.
    #[dialog_common::test]
    fn a_source_resolves_through_its_successors() {
        use super::super::library::Successors;
        assert_eq!(
            Successors(&[]).shipped("/library/core.yaml"),
            "/library/core.yaml"
        );
        assert_eq!(
            NOTEBOOK_TO_NOTATION.shipped("/library/notebook.yaml"),
            "/library/notebook.clj"
        );
        assert_eq!(
            NOTEBOOK_TO_NOTATION.shipped("/library/issue.yaml"),
            "/library/issue.yaml"
        );
        let chain = Successors(&[("a", "b"), ("b", "c")]);
        assert_eq!(chain.shipped("a"), "c");
        let cycle = Successors(&[("a", "b"), ("b", "a")]);
        assert!(["a", "b"].contains(&cycle.shipped("a")));
        assert_eq!(
            Successors::SHIPPED.0.len(),
            super::super::library::SUCCESSORS.len()
        );
    }

    /// A space that installed the notebook from YAML and wrote a notebook
    /// with it moves to the notation port on its next mount: one install of
    /// the lineage stays, recorded from the port; nothing the YAML install
    /// wrote and no other library declares is left, its rules included, so
    /// no rule of the old library fires beside the new one's; every fact
    /// the space wrote stays; the queries the notebook's pages make answer
    /// the same rows; an insert has the one effect it had; and the mount
    /// after finds it current.
    ///
    /// This is what gates listing the pair in
    /// [`super::super::library::SUCCESSORS`].
    #[dialog_common::test]
    async fn a_space_on_the_yaml_notebook_moves_to_its_notation_port() {
        const NOTEBOOK: &str = "notebook:probe";
        let tonk = test_state().await;
        let (key, _) = new_space(&tonk, CORE, "Moving").await;
        assert!(
            install_component(&tonk, &key, CONTENT_BRANCH, NOTEBOOK_SOURCE)
                .await
                .expect("the YAML notebook installs")
        );
        let yaml = component(&tonk, &key, NOTEBOOK_SOURCE)
            .await
            .expect("the YAML install is recorded");
        assert_eq!(yaml.source, NOTEBOOK_SOURCE);

        author(
            &tonk,
            &key,
            &tonk_inspector::notation::create_notation(
                NOTEBOOK,
                "Groceries",
                "# Groceries\n\nmilk\n\neggs",
            )
            .expect("the create notation builds"),
        )
        .await;
        // The tab a notebook page is open in: the site facts its route
        // concepts read.
        const SITE: &str = "site:probe";
        author(
            &tonk,
            &key,
            &format!(
                "notebook/route!:\n  this: {SITE}\n  entity: {NOTEBOOK}\n  repo: \"{key}\"\n  branch: \"{CONTENT_BRANCH}\"\n"
            ),
        )
        .await;
        let (_, blocks) = read_notebook(&tonk, &key, NOTEBOOK).await;
        let mut entities: Vec<String> = blocks.values().cloned().collect();
        entities.push(NOTEBOOK.to_owned());
        entities.push(SITE.to_owned());
        entities.sort();
        let entities: Vec<&str> = entities.iter().map(String::as_str).collect();
        assert!(entities.len() > 1, "the notebook holds blocks: {blocks:?}");
        let written = state_of(&tonk, &key, &entities).await;

        // What the notebook's pages read: the notebook page's route, the
        // index's, and the block directory.
        let pages = [
            "notebook/route:\n  this: ?this\n  entity: ?entity\n  repo: ?repo\n  branch: ?branch\n"
                .to_owned(),
            "notebook/index-route:\n  this: ?this\n  repo: ?repo\n  branch: ?branch\n".to_owned(),
            format!("notebook/block:\n  this: ?this\n  notebook: {NOTEBOOK}\n  source: ?source\n"),
        ];
        let mut answered = Vec::new();
        for query in &pages {
            let mut rows = read_rows(&tonk, &key, query).await;
            rows.sort_by_key(|row| format!("{row:?}"));
            assert!(!rows.is_empty(), "{query} answers before the move");
            answered.push(rows);
        }

        let session = content(&tonk, &key).await;
        let yaml_installed = install_claims(&tonk, &key, &yaml).await;
        let yaml_rules: std::collections::BTreeSet<(String, String)> = live_rules(&tonk, &session)
            .await
            .into_iter()
            .filter(|(rule, _)| yaml_installed.iter().any(|(_, of, _)| of == rule))
            .collect();
        assert!(!yaml_rules.is_empty(), "the YAML notebook installs rules");

        assert!(
            upgrade_seed_with(&tonk, &key, NOTEBOOK_TO_NOTATION)
                .await
                .expect("the mount upgrades"),
            "the mount moves the notebook"
        );

        let session = content(&tonk, &key).await;
        let records = lineage_records(&tonk, &session, NOTEBOOK_SOURCE).await;
        assert_eq!(records.len(), 1, "one install of the notebook stays");
        assert_eq!(records[0].source, NOTEBOOK_NOTATION_SOURCE);
        assert!(records[0].complete);
        assert_eq!(
            running(&tonk, &key).await.source,
            STANDARD_LIBRARY_URL,
            "the main seed is not moved"
        );

        let kept: std::collections::HashSet<Triple> =
            declared_claims(&tonk, NOTEBOOK_NOTATION_SOURCE)
                .await
                .union(&declared_claims(&tonk, STANDARD_LIBRARY_URL).await)
                .cloned()
                .collect();
        let mut left = Vec::new();
        for claim in yaml_installed.difference(&kept) {
            if holds(&tonk, &key, claim).await {
                left.push(claim.clone());
            }
        }
        left.sort();
        assert_eq!(left, Vec::<Triple>::new(), "the YAML install is withdrawn");
        let notation_rules: std::collections::HashSet<String> = kept
            .iter()
            .filter(|(the, _, _)| the.starts_with("dialog.rule/"))
            .map(|(_, of, _)| of.clone())
            .collect();
        for (rule, head) in &yaml_rules {
            if !notation_rules.contains(rule) {
                assert!(
                    !live_rules(&tonk, &session)
                        .await
                        .contains(&(rule.clone(), head.clone())),
                    "the YAML rule {rule} concluding {head} is withdrawn"
                );
            }
        }

        assert_eq!(
            state_of(&tonk, &key, &entities).await,
            written,
            "every fact the space wrote stays"
        );

        for (query, before) in pages.iter().zip(&answered) {
            let mut rows = read_rows(&tonk, &key, query).await;
            rows.sort_by_key(|row| format!("{row:?}"));
            assert_eq!(
                &rows, before,
                "{query} answers the same rows after the move"
            );
        }

        // One insert, after the move: exactly one new block, and one new
        // entry in the notebook's block collection.
        let (reading, blocks) = read_notebook(&tonk, &key, NOTEBOOK).await;
        author(
            &tonk,
            &key,
            &format!(
                "block/insert!:\n  this: ?b0\n  notebook: {NOTEBOOK}\n  source: \"bread\"\n  next: case:none\n  prev: {}\n",
                blocks["eggs"]
            ),
        )
        .await;
        let (inserted, after) = read_notebook(&tonk, &key, NOTEBOOK).await;
        assert_eq!(
            after.len(),
            blocks.len() + 1,
            "one insert, one new block: {blocks:?} then {after:?}"
        );
        assert!(after.contains_key("bread"), "the new block is the insert's");
        assert_eq!(
            inserted.entries.len(),
            reading.entries.len() + 1,
            "one insert, one new entry: {:?} then {:?}",
            reading.entries,
            inserted.entries
        );

        assert!(
            !upgrade_seed_with(&tonk, &key, NOTEBOOK_TO_NOTATION)
                .await
                .expect("the next mount reads"),
            "the next mount finds the space current"
        );
        assert!(
            !install_component(&tonk, &key, CONTENT_BRANCH, NOTEBOOK_NOTATION_SOURCE)
                .await
                .expect("installing the port again reads"),
            "installing the port the space moved to does nothing"
        );
    }

    /// A space whose main seed is a YAML library moves to its notation port
    /// as a component does: one main install stays, recorded from the port,
    /// what only the YAML declared is gone, the rule concluding a concept
    /// both declare is the port's alone, and the space's own facts stay.
    #[dialog_common::test]
    async fn a_main_seed_moves_to_its_notation_port() {
        let tonk = test_state().await;
        let (key, subject) = empty_space(&tonk, "Probe").await;
        let yaml = fetch_library_document(PROBE_SOURCE)
            .await
            .expect("the probe ships");
        let own = repository_name_claims(&subject, "Probe", None).expect("the name encodes");
        install_fresh_from(&tonk, &key, CONTENT_BRANCH, PROBE_SOURCE, &yaml, &own)
            .await
            .expect("the YAML probe installs");
        author(
            &tonk,
            &key,
            "probe/item!:\n  this: id:probe/one\n  label: \"red\"\n\nprobe/legacy!:\n  this: id:probe/one\n  note: \"kept\"\n",
        )
        .await;
        let written = state_of(&tonk, &key, &["id:probe/one"]).await;
        assert_eq!(written.len(), 2, "{written:?}");
        let before = running(&tonk, &key).await;
        assert_eq!(before.source, PROBE_SOURCE);
        let yaml_installed = install_claims(&tonk, &key, &before).await;

        assert!(
            upgrade_seed_with(&tonk, &key, PROBE_TO_NOTATION)
                .await
                .expect("the mount upgrades")
        );

        let session = content(&tonk, &key).await;
        let records = lineage_records(&tonk, &session, PROBE_SOURCE).await;
        assert_eq!(records.len(), 1, "one main install stays");
        assert_eq!(records[0].source, PROBE_NOTATION_SOURCE);
        let kept = declared_claims(&tonk, PROBE_NOTATION_SOURCE).await;
        assert!(!kept.is_empty(), "the port installs");
        for claim in &kept {
            assert!(holds(&tonk, &key, claim).await, "the port's {claim:?}");
        }
        for claim in yaml_installed.difference(&kept) {
            assert!(
                !holds(&tonk, &key, claim).await,
                "the YAML's own {claim:?} is withdrawn"
            );
        }
        let rules = live_rules(&tonk, &session).await;
        let heads: Vec<&String> = rules.iter().map(|(_, head)| head).collect();
        let mut unique = heads.clone();
        unique.dedup();
        assert_eq!(heads.len(), unique.len(), "one rule a head: {rules:?}");
        assert_eq!(rules.len(), 1, "the port's one rule: {rules:?}");

        assert_eq!(
            state_of(&tonk, &key, &["id:probe/one"]).await,
            written,
            "the space's facts stay, the one only the YAML declared among them"
        );
        assert!(
            !space_names(&tonk, &key, &subject).await.is_empty(),
            "the space keeps its name"
        );
        assert!(
            !upgrade_seed_with(&tonk, &key, PROBE_TO_NOTATION)
                .await
                .expect("the next mount reads")
        );
    }

    /// A main seed recorded the way releases before complete installs
    /// recorded one moves too: the uninstall walks every install the YAML
    /// lineage recorded, not only the last.
    #[dialog_common::test]
    async fn a_main_seed_recorded_by_an_earlier_release_moves_to_its_port() {
        let tonk = test_state().await;
        let yaml = fetch_library_document(PROBE_SOURCE)
            .await
            .expect("the probe ships");
        // The probe declares no `tonk/repository`, so the space's name does
        // not ride the install as it did for releases from before.
        let (key, _) = empty_space(&tonk, "Probe").await;
        let seed = seed_version(&yaml);
        super::super::evaluate::evaluate_body_recording(
            &tonk,
            &key,
            CONTENT_BRANCH,
            yaml.clone(),
            &|minted| {
                seed_record_facts(
                    &seed,
                    PROBE_SOURCE,
                    SEED_NONE,
                    SEED_NONE,
                    &encode_seed_version(minted),
                )
            },
        )
        .await
        .expect("the YAML probe installs");
        assert!(!running(&tonk, &key).await.complete);
        let only_yaml = declared_claims(&tonk, PROBE_SOURCE)
            .await
            .difference(&declared_claims(&tonk, PROBE_NOTATION_SOURCE).await)
            .cloned()
            .collect::<Vec<_>>();
        assert!(!only_yaml.is_empty());

        assert!(
            upgrade_seed_with(&tonk, &key, PROBE_TO_NOTATION)
                .await
                .expect("the mount upgrades")
        );
        let moved = running(&tonk, &key).await;
        assert_eq!(moved.source, PROBE_NOTATION_SOURCE);
        assert!(moved.complete);
        assert_eq!(legacy_records(&tonk, &key).await, 0);
        for claim in &only_yaml {
            assert!(!holds(&tonk, &key, claim).await, "{claim:?} is withdrawn");
        }
    }

    /// A successor that does not ship fails the mount with an error, and
    /// leaves the space where it was: the same record, the same head.
    #[dialog_common::test]
    async fn a_successor_that_does_not_ship_leaves_the_space_alone() {
        use super::super::library::Successors;
        let tonk = test_state().await;
        let (key, _) = new_space(&tonk, CORE, "Stays").await;
        assert!(
            install_component(&tonk, &key, CONTENT_BRANCH, NOTEBOOK_SOURCE)
                .await
                .expect("the YAML notebook installs")
        );
        let before = component(&tonk, &key, NOTEBOOK_SOURCE)
            .await
            .expect("recorded");
        let head = content(&tonk, &key).await.handle().revision();

        const MISSING: Successors =
            Successors(&[("/library/notebook.yaml", "/library/notebook-missing.clj")]);
        assert!(upgrade_seed_with(&tonk, &key, MISSING).await.is_err());

        let after = component(&tonk, &key, NOTEBOOK_SOURCE)
            .await
            .expect("still recorded");
        assert_eq!(after.source, before.source);
        assert_eq!(after.seed, before.seed);
        assert_eq!(content(&tonk, &key).await.handle().revision(), head);
    }

    /// Per definition, what a YAML document declares and its notation port
    /// does not declare as the same entity: a name (`id:<name>`) bound to
    /// another entity or to none, an attribute stored under another entity
    /// or not at all, and an entity the YAML pins (writes claims on by a
    /// name of its own, not one derived from what it declares) the port
    /// writes nothing on. Each line names the definition and both sides.
    async fn identity_mismatches(tonk: &TonkState, yaml: &str, notation: &str) -> Vec<String> {
        use std::collections::{BTreeMap, BTreeSet};
        type Claims = BTreeMap<String, BTreeSet<(String, String)>>;
        let by_entity = |claims: std::collections::HashSet<Triple>| {
            let mut out = Claims::new();
            for (the, of, is) in claims {
                out.entry(of).or_default().insert((the, is));
            }
            out
        };
        let entity_of = |shown: &str| {
            shown
                .trim_start_matches("Entity(")
                .trim_end_matches(')')
                .to_owned()
        };
        let names = |claims: &Claims| -> BTreeMap<String, String> {
            claims
                .iter()
                .filter_map(|(entity, held)| {
                    let name = entity.strip_prefix("id:")?;
                    held.iter().find_map(|(the, is)| {
                        (the == "db.name/referent").then(|| (name.to_owned(), entity_of(is)))
                    })
                })
                .collect()
        };
        let attributes = |claims: &Claims| -> BTreeMap<String, String> {
            claims
                .iter()
                .filter_map(|(entity, held)| {
                    held.iter().find_map(|(the, is)| {
                        (the == "db.attribute/id").then(|| (is.clone(), entity.clone()))
                    })
                })
                .collect()
        };
        let rules = |claims: &Claims| -> BTreeSet<String> {
            claims
                .iter()
                .filter(|(_, held)| held.iter().any(|(the, _)| the.starts_with("dialog.rule/")))
                .map(|(entity, _)| entity.clone())
                .collect()
        };

        let yaml_claims = by_entity(declared_claims(tonk, yaml).await);
        let notation_claims = by_entity(declared_claims(tonk, notation).await);
        let (yaml_names, notation_names) = (names(&yaml_claims), names(&notation_claims));
        let (yaml_attributes, notation_attributes) =
            (attributes(&yaml_claims), attributes(&notation_claims));

        let mut mismatches = Vec::new();
        for (name, entity) in &yaml_names {
            match notation_names.get(name) {
                Some(theirs) if theirs == entity => {}
                Some(theirs) => mismatches.push(format!(
                    "name {name}: YAML binds {entity}, the notation {theirs}"
                )),
                None => mismatches.push(format!(
                    "name {name}: YAML binds {entity}, the notation binds nothing"
                )),
            }
        }
        for (relation, entity) in &yaml_attributes {
            match notation_attributes.get(relation) {
                Some(theirs) if theirs == entity => {}
                Some(theirs) => mismatches.push(format!(
                    "attribute {relation}: YAML stores {entity}, the notation {theirs}"
                )),
                None => mismatches.push(format!(
                    "attribute {relation}: YAML stores {entity}, the notation stores none"
                )),
            }
        }
        // What is derived from a declaration (a name's anchor, an
        // attribute's or a concept's entity, a rule) is compared above
        // or need not match; every other entity the YAML writes on is one
        // it pins.
        let derived: BTreeSet<String> = yaml_names
            .values()
            .cloned()
            .chain(yaml_attributes.values().cloned())
            .chain(rules(&yaml_claims))
            .collect();
        for entity in yaml_claims.keys() {
            if entity.starts_with("id:") || derived.contains(entity) {
                continue;
            }
            if !notation_claims.contains_key(entity) {
                mismatches.push(format!(
                    "pinned {entity}: YAML writes on it, the notation writes nothing"
                ));
            }
        }
        mismatches
    }

    /// The identity report: for each YAML document and its notation port
    /// (every pair [`super::super::library::SUCCESSORS`] lists, and the ports
    /// the library ships), the definitions whose name, attribute or pinned
    /// entity the port declares differently. A port may change an identity:
    /// moving a space to the port is what migrates its facts. So nothing is
    /// gated on the report being empty. It is compared with the checked-in
    /// `tests/fixtures/library/identity-report.txt`, so a change in it is
    /// seen and reviewed. What gates listing a pair is behavioural: the moves
    /// `a_space_on_the_yaml_notebook_moves_to_its_notation_port` and
    /// `a_main_seed_moves_to_its_notation_port` pin.
    ///
    /// When a port or the notation changes the report, update the fixture
    /// with what this test prints.
    #[dialog_common::test]
    async fn the_identity_report_is_the_reviewed_one() {
        const EXPECTED: &str = include_str!("../../tests/fixtures/library/identity-report.txt");
        let tonk = test_state().await;
        let pairs: std::collections::BTreeSet<(&str, &str)> = super::super::library::SUCCESSORS
            .iter()
            .copied()
            .chain([
                ("/library/issue.yaml", "/library/issue.clj"),
                ("/library/notebook.yaml", "/library/notebook.clj"),
            ])
            .collect();
        let mut report = String::new();
        for (yaml, notation) in pairs {
            let mismatches = identity_mismatches(&tonk, yaml, notation).await;
            report.push_str(&format!(
                "## {yaml} -> {notation}: {} mismatches\n",
                mismatches.len()
            ));
            for line in mismatches {
                report.push_str(&line);
                report.push('\n');
            }
        }
        println!("{report}");
        assert!(
            report == EXPECTED,
            "the identity report changed; review it and update \
             tests/fixtures/library/identity-report.txt with:\n{report}"
        );
    }

    /// The identity check finds what it is for: a document agrees with
    /// itself, and the probe's port is found to drop exactly the concept it
    /// drops.
    #[dialog_common::test]
    async fn the_identity_check_tells_a_faithful_port_from_an_unfaithful_one() {
        let tonk = test_state().await;
        let faithful =
            identity_mismatches(&tonk, PROBE_NOTATION_SOURCE, PROBE_NOTATION_SOURCE).await;
        assert_eq!(faithful, Vec::<String>::new());
        let probe = identity_mismatches(&tonk, PROBE_SOURCE, PROBE_NOTATION_SOURCE).await;
        assert!(
            probe.iter().all(|line| line.contains("probe/legacy")),
            "only what the port drops: {probe:?}"
        );
        assert!(
            probe.iter().any(|line| line.contains("legacy-note")),
            "the dropped attribute is named: {probe:?}"
        );
    }

    /// A profile that installed the YAML profile library moves to its port
    /// in the notation: one installation stays, recorded from the port,
    /// what only the YAML declared is withdrawn, and a fact the profile
    /// wrote stays.
    #[dialog_common::test]
    async fn a_profile_on_the_yaml_library_moves_to_its_notation_port() {
        const YAML: &str = "/library/profile.yaml";
        const NOTATION: &str = "/library/profile.clj";
        let tonk = test_state().await;
        let yaml = fetch_library_document(PROBE_SOURCE)
            .await
            .expect("the probe ships");
        let notation = fetch_library_document(PROBE_NOTATION_SOURCE)
            .await
            .expect("the port ships");
        reconcile_profile_library_from_source(&tonk, YAML, yaml.clone())
            .await
            .expect("the YAML profile library installs");
        let session = tonk
            .reactor
            .profile_repository()
            .branch(&tonk.active_branch)
            .acquire(&tonk.operator)
            .await
            .expect("the profile branch opens");
        let before = profile_library_installations(&tonk, &session)
            .await
            .expect("the installations read");
        assert_eq!(before.len(), 1);
        assert_eq!(before[0].available.source.0, YAML);

        tonk.reactor
            .profile_repository()
            .branch(&tonk.active_branch)
            .transaction()
            .assert(super::super::claim::RawClaim {
                the: "xyz.example.probe/label".parse().expect("an attribute"),
                of: "id:probe/mine".parse().expect("an entity"),
                is: dialog_corpus::Value::String("mine".to_owned()),
                policy: dialog_corpus::Cardinality::One,
            })
            .commit()
            .perform(&tonk.operator)
            .await
            .expect("the profile's own fact commits");

        let only_yaml: Vec<super::super::claim::RawClaim> = library_assertions(&yaml, "probe")
            .await
            .expect("the YAML lowers")
            .into_iter()
            .filter(|claim| {
                claim.the.to_string().contains("legacy") || claim.of.to_string().contains("legacy")
            })
            .collect();
        assert!(!only_yaml.is_empty(), "the YAML declares probe/legacy");

        let outcome = reconcile_profile_library_from_source(&tonk, NOTATION, notation)
            .await
            .expect("the port reconciles");
        assert!(
            matches!(outcome, ProfileLibraryOutcome::Repaired { .. }),
            "{outcome:?}"
        );

        let session = tonk
            .reactor
            .profile_repository()
            .branch(&tonk.active_branch)
            .acquire(&tonk.operator)
            .await
            .expect("the profile branch opens");
        let after = profile_library_installations(&tonk, &session)
            .await
            .expect("the installations read");
        assert_eq!(after.len(), 1, "one installation stays");
        assert_eq!(after[0].available.source.0, NOTATION);
        for claim in &only_yaml {
            let live = live_claims(&tonk, &session, &[claim.of.to_string().as_str()])
                .await
                .expect("the claims read");
            assert!(
                !live
                    .iter()
                    .any(|held| claim_identity(held) == claim_identity(claim)),
                "{:?} is withdrawn",
                claim_identity(claim)
            );
        }
        let mine = live_claims(&tonk, &session, &["id:probe/mine"])
            .await
            .expect("the claims read");
        assert_eq!(mine.len(), 1, "the profile's own fact stays");
    }

    /// A notation document's version is the hash of its text: an edit to
    /// it moves the version and a mount installs it, the same text keeps
    /// it, and an edit to another document leaves it.
    #[dialog_common::test]
    async fn an_edit_to_a_notation_document_upgrades_the_space() {
        let tonk = test_state().await;
        let shipped = fetch_library_document(NOTEBOOK_NOTATION_SOURCE)
            .await
            .expect("the port ships");
        let version = super::super::library::version_of(NOTEBOOK_NOTATION_SOURCE, &shipped).await;
        assert_eq!(
            version,
            super::super::library::version_of(NOTEBOOK_NOTATION_SOURCE, &shipped).await
        );
        let edited = format!("{shipped}\n; an edit\n");
        assert_ne!(
            version,
            super::super::library::version_of(NOTEBOOK_NOTATION_SOURCE, &edited).await
        );

        let (key, _) = new_space(&tonk, CORE, "Edited").await;
        assert!(
            install_component(&tonk, &key, CONTENT_BRANCH, NOTEBOOK_NOTATION_SOURCE)
                .await
                .expect("the port installs")
        );
        let installed = component(&tonk, &key, NOTEBOOK_NOTATION_SOURCE)
            .await
            .expect("recorded");
        assert_eq!(installed.seed.to_string(), version);

        // An edit elsewhere in the library: the mount finds the notebook
        // current, since its own text did not change.
        let session = content(&tonk, &key).await;
        assert!(
            !upgrade_components(&tonk, &key, &session)
                .await
                .expect("the mount reads"),
            "an unchanged notation document is current"
        );
        let views = fetch_library_document("/library/notebook-views.clj")
            .await
            .expect("the views ship");
        assert_eq!(
            version,
            super::super::library::version_of(NOTEBOOK_NOTATION_SOURCE, &shipped).await,
            "the version reads nothing but the document ({} bytes of views beside it)",
            views.len()
        );

        assert!(
            install_seed(&tonk, &key, &session, installed, edited.clone())
                .await
                .expect("the edit installs"),
            "an edited notation document upgrades the space"
        );
        let moved = component(&tonk, &key, NOTEBOOK_NOTATION_SOURCE)
            .await
            .expect("recorded");
        assert_eq!(
            moved.seed.to_string(),
            super::super::library::version_of(NOTEBOOK_NOTATION_SOURCE, &edited).await
        );
        assert_eq!(moved.source, NOTEBOOK_NOTATION_SOURCE);
    }
}

#[cfg(all(test, not(all(target_arch = "wasm32", target_os = "unknown"))))]
mod library_quarantine_tests {
    use super::*;

    /// The rules `branch` of `repo` sets aside, read as
    /// `dialog.rule/quarantined`.
    async fn quarantined(tonk: &TonkState, repo: &str, branch: &str) -> Vec<String> {
        let predicate: dialog_query::ConceptDescriptor =
            serde_json::from_value(serde_json::json!({ "with": {
                "concept": { "the": "dialog.rule/quarantined", "as": "Entity" }
            }}))
            .expect("a descriptor");
        let mut terms = dialog_query::Parameters::new();
        terms.insert("this".into(), dialog_query::Term::var("this"));
        terms.insert("concept".into(), dialog_query::Term::var("concept"));
        tonk.reactor
            .repository(repo)
            .branch(branch)
            .query(dialog_query::ConceptQuery { predicate, terms })
            .perform(&tonk.operator)
            .await
            .expect("the quarantine reads")
            .iter()
            .map(|row| format!("{row:?}"))
            .collect()
    }

    /// dialog sets aside a rule that closes a cycle through an absence
    /// test, so a library rule that does is silently left out. None of
    /// the standard libraries may: each is installed onto a space, and
    /// the profile library onto the profile branch, and neither sets any
    /// rule aside.
    ///
    /// Native only: it needs a whole worker state, which the native test
    /// fixture builds. dialog's quarantine runs the same on wasm, covered
    /// by dialog-repository's `transaction::quarantine` tests.
    #[dialog_common::test]
    async fn no_standard_library_rule_is_set_aside() {
        let state = crate::router::command::tests::native::test_state().await;
        let key = create_space_inner(&state, "Library audit", None)
            .await
            .expect("the space creates");
        let tonk = state.read().await;
        for (name, body) in [
            (
                "code-editor",
                include_str!("../../../tonk-core/assets/library/code-editor.yaml"),
            ),
            (
                "language/python",
                include_str!("../../../tonk-core/assets/library/language/python.yaml"),
            ),
            (
                "issue",
                include_str!("../../../tonk-core/assets/library/issue.yaml"),
            ),
            (
                "meta",
                include_str!("../../../tonk-core/assets/library/meta.yaml"),
            ),
            (
                "notebook",
                include_str!("../../../tonk-core/assets/library/notebook.yaml"),
            ),
            (
                "prose-editor",
                include_str!("../../../tonk-core/assets/library/prose-editor.yaml"),
            ),
            (
                "table",
                include_str!("../../../tonk-core/assets/library/table.yaml"),
            ),
            (
                "tasks",
                include_str!("../../../tonk-core/assets/library/tasks.yaml"),
            ),
            (
                "tree-inspector",
                include_str!("../../../tonk-core/assets/library/tree-inspector.yaml"),
            ),
            (
                "version-control",
                include_str!("../../../tonk-core/assets/library/version-control.yaml"),
            ),
        ] {
            // Parsed where the library lives, as an install parses it, so a
            // component's `!include`s resolve.
            let syntax = super::super::library::parse(body)
                .await
                .unwrap_or_else(|error| panic!("the {name} library parses: {error}"));
            super::super::evaluate::seed_syntax_on_branch(
                &tonk,
                tonk.reactor.repository(&key).branch(CONTENT_BRANCH),
                syntax,
            )
            .await
            .unwrap_or_else(|error| panic!("the {name} library installs: {error}"));
        }
        assert_eq!(
            quarantined(&tonk, &key, CONTENT_BRANCH).await,
            Vec::<String>::new(),
            "no space library rule is set aside"
        );

        reconcile_profile_library_from(
            &tonk,
            include_str!("../../../tonk-core/assets/library/profile.yaml").to_owned(),
        )
        .await
        .expect("the profile library installs");
        let profile = tonk.reactor.profile_repository().name().to_owned();
        assert_eq!(
            quarantined(&tonk, &profile, &tonk.active_branch).await,
            Vec::<String>::new(),
            "no profile library rule is set aside"
        );
    }
}

#[cfg(test)]
mod meta_migration_tests {
    use super::*;

    /// A space an earlier release wrote has its meta branch laid out the
    /// earlier way too. The writes into it from this module (an upstream
    /// recorded on `PUT /api/repository/{key}`, a join renewed) go through
    /// dialog's `Branch` directly, not the reactor, so they move the branch
    /// to this release's format first; a commit into the earlier layout is
    /// refused.
    ///
    /// Native only: it needs a whole worker state, which the native test
    /// fixture builds. The refusal itself is pinned on both targets by
    /// dialog-repository's `a_branch_an_earlier_release_wrote_is_migrated_once`.
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    #[dialog_common::test]
    async fn a_meta_branch_an_earlier_release_wrote_is_migrated_before_it_is_written() {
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
