//! Redeeming an invite URL, atomically.
//!
//! A join is externally a single transition: either the recipient ends
//! up holding a usable replica of the invited subject, or nothing they
//! can see about their profile changed.
//!
//! ```text
//! parse -> verify audience -> build candidate chain
//!       -> mount replica (hidden) -> save candidate authority
//!       -> pull -> validate -> commit claim
//!       -> index replica (visible) -> backup -> navigate
//! ```
//!
//! [`prepare_join`] does the reads: parse the URL, check the invite is
//! addressed to this identity, and build the candidate delegation chain
//! in memory. [`perform_join`] is then plain dialog against the durable
//! replica: mount it hidden, save the candidate chain (the pull's forks
//! prove with it, and the remote honouring or refusing them is the
//! authorization verdict), pull, validate what the remote served, and
//! commit the roster claim — then save the accepted authority and only
//! then index the replica in the profile.
//!
//! Atomicity needs no side store: a mounted-but-unindexed repository is
//! invisible and resumable, content-addressed blocks are unobservable
//! until a head references them, and a candidate chain the remote
//! refused is inert authority that delegation pruning reclaims.
//!
//! Two outcomes:
//!
//! - **Joined** — there was no replica for this subject; one was
//!   created, keyed by the subject DID. The name is not chosen here:
//!   it lives in the shared repository's content branch and arrives
//!   over the staged pull. 201 Created.
//! - **Renewed** — the recipient already had a replica for this
//!   subject. The chain was still saved (so the recipient picks
//!   up any new access this invite carries — e.g. an extension of
//!   an expiring delegation), but no replica was created. 200 OK.
//!
//! Both branches return a [`RepositoryInfo`] for the replica the
//! recipient ends up at, so the UI navigates to
//! `/space/{repository.name}` regardless of outcome. The `outcome`
//! tag in the JSON body lets callers iterate on UX without
//! changing the wire format.
//!
//! Local replica DID == invited subject DID: dialog's
//! `space.create()` accepts a verifier-only credential, and
//! commits are signed by operator/profile authority rather than
//! the repo credential. Sharing a DID across users keeps
//! `Replica.this` (`hash(profile, subject)`) and the sigil glyph
//! stable everyone-side.
//!
//! Invite URLs carry bearer authority in their query and fragment, so
//! no type in this module renders one: [`PreparedJoin`] and
//! [`JoinFailure`] both redact, and failure copy is fixed text chosen
//! from a closed set rather than anything an upstream response said.

use ::axum::{Json, extract::State, http::StatusCode};
use dialog_capability::access::{AuthorizeError, Prove, Retain};
use dialog_capability::{Fork, Provider};
use dialog_corpus::{Changes, Entity, Relation, Selector, Statement as _, Value};
use dialog_credentials::Credential;
use dialog_effects::archive::Get;
use dialog_query::{Output as _, Query, Term};
use dialog_remote_ucan::UcanAddress;
use dialog_repository::{
    Branch, RemoteSite, Repository, RepositoryExt as _, ResolveEnv, SiteAddress,
};
use dialog_ucan::{Ucan, UcanDelegation};
use dialog_ucan_core::DelegationChain;
use dialog_varsig::Did;
use futures_util::StreamExt as _;
use serde::{Deserialize, Serialize};
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
use tokio::sync::oneshot;
use tonk_account::prefix::SPACE_ROOT_SITE_PREFIX;
use tonk_common::log;
use tonk_handler_macros::wasm_compat;
use tonk_invite::{Invite, InviteAudience, Ticket};
use tonk_schema::{
    Invitation, InvitationExecution, InvitedVia, MemberName, MemberRole, Membership, Replica,
    RepositoryName, SeedKind, prelude::DidExt as _,
};
use tonk_worker_api::JoinFailureKind;
use zeroize::Zeroizing;

use super::AppState;
use super::repository::{
    BranchConfiguration, RemoteConfiguration, RepositoryConfiguration, RepositoryInfo,
    UpstreamConfiguration, build_repository_info, record_initialized_replica_in_profile,
    record_replica_local_meta,
};
use crate::{TonkWorkerError, reactor::ReactorError, worker::TonkState};

/// Default upstream branch wired up when the invite carries a
/// `remote=` URL.
const DEFAULT_BRANCH: &str = "main";

/// Default remote name used for the access service URL.
const DEFAULT_REMOTE: &str = "origin";

/// The bookmark the space route mounts (`<tonk-display model=tonk/space>`).
/// A replica whose content cannot resolve it renders "Model not found"
/// instead of the space, so a join that would land there is not a join.
const SPACE_MODEL_NAME: &str = "tonk/space";

/// Attribute binding a bookmark name to the entity it refers to.
const NAME_REFERENT: &str = "db.name/referent";

/// What a declaration writes on the relation it declares: that it's there is
/// what separates "the name resolves" from "the model behind it exists".
const CONCEPT_MARKER: &str = "dialog.concept/value";

/// The provider surface a branch read, commit, or remote fallback needs.
///
/// The join's helpers (validation, roster reads, the pull wrapper) are
/// generic over this bundle rather than over `TonkState`, so they can be
/// exercised against any operator that provides it.
pub(crate) trait BranchEnv:
    ResolveEnv + Provider<Prove<Ucan>> + Provider<Retain<Ucan>> + Provider<Fork<RemoteSite, Get>>
{
}

impl<T> BranchEnv for T where
    T: ResolveEnv
        + Provider<Prove<Ucan>>
        + Provider<Retain<Ucan>>
        + Provider<Fork<RemoteSite, Get>>
{
}

/// Body of `POST /api/profile/join`.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct JoinRequest {
    /// Full invite URL including any `#fragment`.
    ///
    /// Audience-open invites carry the ephemeral seed in the URL
    /// fragment; browsers never send fragments with `fetch`, so the
    /// caller must read `window.location.href` client-side and
    /// forward the complete string.
    pub url: String,
}

/// Body of a successful `POST /api/profile/join` response.
///
/// The `outcome` discriminator splits "we created a new local
/// replica for you" from "you already had one; we just refreshed
/// your access." UIs can navigate to `repository.name` either
/// way — only the toast / banner copy differs.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum JoinResponse {
    /// A new local replica was created for the invited subject
    /// under the requested name. Status 201.
    Joined {
        /// Repository info for the freshly created replica.
        repository: RepositoryInfo,
    },
    /// The recipient already had a replica for this subject. The
    /// invite's delegation chain was saved (renewing access if
    /// the invite carried fresh delegations) but no new replica
    /// was created and the requested name is ignored. Status 200.
    Renewed {
        /// Repository info for the existing replica the recipient
        /// will land in.
        repository: RepositoryInfo,
    },
}

/// A terminal join classification plus operator-facing context.
///
/// `detail` is assembled from typed error variants, HTTP statuses, and
/// stable service codes only. The invite URL, its fragment, the
/// delegation bytes, and upstream response bodies never reach it, which
/// is what makes this type safe to render.
pub(crate) struct JoinFailure {
    kind: JoinFailureKind,
    detail: String,
}

/// Renders the same tag the overlay shows, so a log line and the state
/// the recipient is looking at name the failure identically.
impl std::fmt::Debug for JoinFailure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("JoinFailure")
            .field("kind", &self.kind.as_str())
            .field("detail", &self.detail)
            .finish()
    }
}

impl JoinFailure {
    fn new(kind: JoinFailureKind, detail: impl Into<String>) -> Self {
        let detail = detail.into();
        // The only place the detail is ever emitted. Every recipient-facing
        // surface shows the kind's fixed copy so an upstream body cannot
        // leak, which leaves a failed join otherwise undiagnosable: one
        // sentence on screen standing for any of a dozen causes. Logged at
        // construction so every constructor is covered by one line.
        log!("join failed ({}): {detail}", kind.as_str());
        Self { kind, detail }
    }

    /// The classification, for the caller that renders a terminal state.
    pub(crate) fn kind(&self) -> JoinFailureKind {
        self.kind
    }

    pub(crate) fn malformed(detail: impl Into<String>) -> Self {
        Self::new(JoinFailureKind::Malformed, detail)
    }

    fn audience_mismatch(detail: impl Into<String>) -> Self {
        Self::new(JoinFailureKind::AudienceMismatch, detail)
    }

    fn revoked(detail: impl Into<String>) -> Self {
        Self::new(JoinFailureKind::Revoked, detail)
    }

    fn unavailable(detail: impl Into<String>) -> Self {
        Self::new(JoinFailureKind::Unavailable, detail)
    }

    fn refused(detail: impl Into<String>) -> Self {
        Self::new(JoinFailureKind::Refused, detail)
    }

    pub(crate) fn claim_failed(detail: impl Into<String>) -> Self {
        Self::new(JoinFailureKind::ClaimFailed, detail)
    }

    fn private(detail: impl Into<String>) -> Self {
        Self::new(JoinFailureKind::Private, detail)
    }
}

impl From<JoinFailure> for TonkWorkerError {
    fn from(failure: JoinFailure) -> Self {
        let kind = failure.kind();
        let message = kind.message().to_string();
        match kind {
            JoinFailureKind::Malformed => TonkWorkerError::Router(message),
            JoinFailureKind::AudienceMismatch => TonkWorkerError::Forbidden(message),
            JoinFailureKind::Expired => TonkWorkerError::Upstream {
                status: 410,
                code: Some("PASSLINK_EXPIRED".into()),
                message,
            },
            JoinFailureKind::Revoked => TonkWorkerError::Upstream {
                status: 403,
                code: Some("CREDENTIAL_REVOKED".to_string()),
                message,
            },
            JoinFailureKind::Unavailable => TonkWorkerError::Upstream {
                status: 503,
                code: Some("JOIN_UNAVAILABLE".to_string()),
                message,
            },
            JoinFailureKind::Refused | JoinFailureKind::Trial => TonkWorkerError::Upstream {
                status: 403,
                code: Some("JOIN_REFUSED".to_string()),
                message,
            },
            JoinFailureKind::Outdated => TonkWorkerError::Upstream {
                status: 426,
                code: Some(super::sync::NEWER_FORMAT.to_string()),
                message,
            },
            JoinFailureKind::ClaimFailed => TonkWorkerError::Internal(message),
            JoinFailureKind::Private => TonkWorkerError::Forbidden(message),
        }
    }
}

/// The terminal classifications, their fixed copy, and how each one
/// reaches the caller. Pure data, so this runs on both targets.
#[cfg(test)]
mod failure_vocabulary {
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    use wasm_bindgen_test::wasm_bindgen_test_configure;
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    wasm_bindgen_test_configure!(run_in_service_worker);

    use super::{AuthorizeError, JoinFailure, JoinFailureKind};
    use crate::TonkWorkerError;

    const KINDS: [JoinFailureKind; 10] = [
        JoinFailureKind::Malformed,
        JoinFailureKind::AudienceMismatch,
        JoinFailureKind::Revoked,
        JoinFailureKind::Expired,
        JoinFailureKind::Unavailable,
        JoinFailureKind::Refused,
        JoinFailureKind::Outdated,
        JoinFailureKind::ClaimFailed,
        JoinFailureKind::Private,
        JoinFailureKind::Trial,
    ];

    #[dialog_common::test]
    fn it_fixes_the_message_for_every_kind() {
        let messages: Vec<&str> = KINDS.iter().map(|kind| kind.message()).collect();
        assert_eq!(
            messages,
            vec![
                "This passlink is invalid.",
                "This invite was issued to a different identity.",
                "This invite has been revoked.",
                "This passlink expired. Ask for a new one.",
                "Tonk could not open this space. Try again.",
                "This space's host declined the invite. Its owner needs to check the space's plan.",
                "This space was moved by a newer version of tonk. Update the app to open it.",
                "Tonk could not join this space.",
                "This space is private. Ask someone in it for a passlink.",
                "This is a trial of Tonk. It does not open spaces kept anywhere else, so that nothing real is changed by it.",
            ],
        );
    }

    #[dialog_common::test]
    fn it_tags_every_kind_distinctly() {
        let tags: Vec<&str> = KINDS.iter().map(|kind| kind.as_str()).collect();
        assert_eq!(
            tags,
            vec![
                "malformed",
                "audience-mismatch",
                "revoked",
                "expired",
                "unavailable",
                "refused",
                "outdated",
                "claim-failed",
                "private",
                "trial",
            ],
        );
    }

    /// The classification the overlay reads is the one the failure was
    /// raised with — a log line and the state on screen never disagree.
    #[dialog_common::test]
    fn it_carries_its_classification_to_the_overlay() {
        let failure = JoinFailure::unavailable("remote answered 503");
        assert_eq!(failure.kind(), JoinFailureKind::Unavailable);
        assert!(
            format!("{failure:?}").contains("unavailable"),
            "a rendered failure names its tag"
        );
    }

    /// The detail a failure carries is for logs; the recipient only ever
    /// sees the fixed copy, so nothing an upstream said can leak through
    /// the route body.
    #[dialog_common::test]
    fn it_never_returns_the_operator_detail_to_the_caller() {
        let failure = JoinFailure::revoked("remote refused with 403");
        let error: TonkWorkerError = failure.into();
        let TonkWorkerError::Upstream {
            status,
            code,
            message,
        } = error
        else {
            panic!("a revoked join is an upstream refusal");
        };
        assert_eq!(status, 403);
        assert_eq!(code.as_deref(), Some("CREDENTIAL_REVOKED"));
        assert_eq!(message, JoinFailureKind::Revoked.message());
    }

    #[dialog_common::test]
    fn it_reports_an_unreachable_remote_as_retryable() {
        let error: TonkWorkerError = JoinFailure::unavailable("no route").into();
        let TonkWorkerError::Upstream { status, code, .. } = error else {
            panic!("an unreachable remote is an upstream failure");
        };
        assert_eq!(status, 503);
        assert_eq!(code.as_deref(), Some("JOIN_UNAVAILABLE"));
    }

    /// A policy refusal is the REMOTE's verdict on a chain that proved
    /// out, not a local breakage. It landed in the `_` catch-all and was
    /// reported as `claim-failed` ("Tonk could not join this space"),
    /// which blames this device for a decision taken on the server —
    /// the real one being an unprovisioned subject, which no amount of
    /// retrying or re-inviting fixes.
    #[dialog_common::test]
    fn it_reports_a_policy_refusal_as_the_remotes_verdict() {
        let failure = super::classify_authorization(&AuthorizeError::PolicyViolation {
            predicate: "subject is provisioned by an active customer".to_string(),
        });

        assert_eq!(failure.kind(), JoinFailureKind::Refused);
        assert!(
            !failure.kind().retryable(),
            "the same request will be refused again until the owner acts"
        );

        let TonkWorkerError::Upstream { status, code, .. } = TonkWorkerError::from(failure) else {
            panic!("a refusal is the upstream's answer, not an internal fault");
        };
        assert_eq!(status, 403);
        assert_eq!(code.as_deref(), Some("JOIN_REFUSED"));
    }

    #[dialog_common::test]
    fn it_separates_a_wrong_recipient_from_a_bad_link() {
        assert!(matches!(
            TonkWorkerError::from(JoinFailure::audience_mismatch("not this root")),
            TonkWorkerError::Forbidden(_)
        ));
        assert!(matches!(
            TonkWorkerError::from(JoinFailure::malformed("no access parameter")),
            TonkWorkerError::Router(_)
        ));
    }
}

/// A parsed, audience-verified invite and everything the later stages
/// need to decide what this join has to prove.
///
/// Holds the invite, whose open form carries a bearer seed, so it
/// deliberately has no derived `Debug`.
pub(crate) struct PreparedJoin {
    invite: Invite,
    /// Derived from the chain *as parsed*, before any redelegation
    /// changes the leaf.
    invitation: Invitation,
    /// Audience metadata recorded beside the invitation.
    invitation_execution: InvitationExecution,
    subject: Did,
    key: String,
    /// The account the chain terminates at: the passkey root when one is
    /// linked, the onboarding account otherwise.
    member: Did,
    /// The candidate chain, ending at `member`.
    chain: DelegationChain,
    /// The account's grant to this device, which the staged proof walk
    /// composes the candidate chain onto.
    device_grant: DelegationChain,
    /// Access service the invite carried, if any.
    remote_url: Option<String>,
    /// Explicit revocation relay the invite carried, if any.
    revocation_url: Option<String>,
    /// A replica for this subject is already recorded in the profile.
    existing: bool,
}

impl std::fmt::Debug for PreparedJoin {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("PreparedJoin")
            .field("subject", &self.subject)
            .field("member", &self.member)
            .field("existing", &self.existing)
            .finish_non_exhaustive()
    }
}

impl PreparedJoin {
    /// Whether the remote has to honour the candidate chain before
    /// anything durable changes.
    ///
    /// Every remote-backed attempt, including a renewal, proves that the
    /// candidate authority is still accepted before it becomes durable.
    /// The exception is an existing owner redeeming its own link: it already
    /// holds root authority and usable local content, so no candidate access
    /// is being added.
    fn needs_remote_authorization(&self) -> bool {
        self.remote_url.is_some() && !(self.existing && self.is_self_claim())
    }

    /// Whether the current root minted the invitation it is claiming.
    ///
    /// An existing owner already holds the subject's root authority and
    /// usable local content, so redeeming its own link adds no candidate
    /// authority for the remote to authorize.
    fn is_self_claim(&self) -> bool {
        self.invitation.inviter.0 == self.member.this()
    }

    /// Whether this attempt has to produce usable initial content.
    ///
    /// Only a new replica does: an existing one is already readable, and
    /// a renewal does not replace its content.
    fn installs_replica(&self) -> bool {
        !self.existing
    }
}

/// Redeem an invite URL to this device's account.
#[wasm_compat]
pub async fn join(
    State(state): State<AppState>,
    Json(body): Json<JoinRequest>,
) -> Result<(StatusCode, Json<JoinResponse>), TonkWorkerError> {
    // A read guard, as the page's join command takes: the join is network
    // bound (a pull, validation and roster reads against the remote), and
    // a write guard held across it stalls every other request.
    let tonk = state.read().await.clone();
    let outcome = join_invite(&tonk, &body.url).await?;
    log!(
        "POST /api/profile/join -> subject {} (key {})",
        outcome.subject,
        outcome.key
    );
    joined_response(&tonk, outcome).await
}

/// Load the committed replica and shape the route's success body.
async fn joined_response(
    tonk: &TonkState,
    outcome: JoinOutcome,
) -> Result<(StatusCode, Json<JoinResponse>), TonkWorkerError> {
    let repository = tonk
        .profile
        .space(outcome.key.as_str())
        .load()
        .perform(&tonk.operator)
        .await
        .map_err(|error| {
            TonkWorkerError::Internal(format!("failed to load the joined replica: {error}"))
        })?;
    let info = build_repository_info(tonk, &outcome.key, &repository).await;
    Ok(if outcome.renewed {
        (
            StatusCode::OK,
            Json(JoinResponse::Renewed { repository: info }),
        )
    } else {
        (
            StatusCode::CREATED,
            Json(JoinResponse::Joined { repository: info }),
        )
    })
}

/// The result of a successful join: the routing key, subject DID, and
/// whether the replica pre-existed (`renewed`) or was freshly created.
/// Deliberately repository-free so the concrete `Repository<R>` type
/// (which differs between the load and create paths) doesn't leak into
/// the signature — callers re-load by key if they need the handle.
pub(crate) struct JoinOutcome {
    /// The routing/storage key (subject DID suffix).
    pub key: String,
    /// The joined subject DID.
    pub subject: Did,
    /// `true` when a replica already existed (renewed access, no new
    /// replica); `false` when a fresh replica was created.
    pub renewed: bool,
}

/// The one join operation: the HTTP join and the `:tonk/join` command
/// both run through it.
///
/// Every join is durable, to whatever account this device has: the
/// passkey root when one is linked, the onboarding account otherwise.
/// Accreditation re-roots the membership from the custodied invite
/// seed, so a join never has to be redone.
///
/// A failure at any stage leaves the recipient's profile, repository
/// list, roster, and claim backup exactly as they can see them: what a
/// failed [`perform_join`] leaves behind — a hidden unindexed replica,
/// unreferenced content-addressed blocks, an unused candidate chain —
/// is invisible, resumable, and reclaimed by pruning.
pub(crate) async fn join_invite(tonk: &TonkState, url: &str) -> Result<JoinOutcome, JoinFailure> {
    // Another host's link carried to this one (`/join/{link}`) joins as
    // that link: claimed from its own host, recorded in this profile.
    let carried = tonk_invite::join_address::carried(url);
    let url = carried.as_deref().unwrap_or(url);
    super::trial::admit(url).map_err(|error| JoinFailure::new(JoinFailureKind::Trial, error))?;
    // A space's bare address names no invite: it opens the space for
    // whoever can read it.
    if let Some(public) = Ticket::public_for_url(url)
        .map_err(|error| JoinFailure::malformed(format!("space address did not parse: {error}")))?
    {
        return open_space(tonk, public).await;
    }
    // Per-phase wall clock, logged on success: the perform phase is the
    // network-bound one (pull + validation + roster reads against the
    // remote), so a slow join in the field can be attributed to the
    // network or to local work without reproducing it.
    let started = web_time::Instant::now();
    let prepared = prepare_join(tonk, url).await?;
    let prepared_at = web_time::Instant::now();
    let outcome = perform_join(tonk, prepared).await?;
    log!(
        "join: prepared {}ms, performed {}ms",
        prepared_at.duration_since(started).as_millis(),
        prepared_at.elapsed().as_millis()
    );
    Ok(outcome)
}

/// Open a space this device holds no replica of from its address,
/// `/space/{did}` or any route under it: with access this profile already
/// holds, or else with a ticket the space keeps, the account's own ahead
/// of the public one (see [`claim_space_ticket`]).
///
/// Neither ticket makes its redeemer a member: nothing this does writes
/// to the space, no roster claim, no retained hop, no custodied seed. The
/// public ticket grants only `/use/get`; the account's grants whatever it
/// was issued with. The ticket is saved in the profile, where it proves
/// through the account's powerline, so the next open finds it here rather
/// than claiming again.
///
/// [`JoinFailure::private`] when the space keeps neither ticket and the
/// profile holds no access to it.
async fn open_space(tonk: &TonkState, ticket: Ticket) -> Result<JoinOutcome, JoinFailure> {
    let subject = ticket.subject().clone();
    let key = subject.repo_key().to_owned();
    let existing = find_replica_for_subject(tonk, &subject)
        .await
        .map_err(|error| {
            JoinFailure::claim_failed(format!("failed to look up the local replica: {error}"))
        })?;
    if existing {
        return Ok(JoinOutcome {
            key,
            subject,
            renewed: true,
        });
    }

    let (account, device_grant) = crate::router::account::current_account(tonk)
        .await
        .map_err(|error| {
            JoinFailure::claim_failed(format!("failed to resolve the account: {error}"))
        })?;
    super::public_access::ensure_powerline(tonk, &account)
        .await
        .map_err(|error| JoinFailure::claim_failed(format!("public powerline: {error}")))?;
    super::public_access::save(tonk, device_grant.clone())
        .await
        .map_err(|error| JoinFailure::claim_failed(format!("device grant: {error}")))?;

    if !super::public_access::can_read(tonk, &subject).await {
        let chain = claim_space_ticket(tonk, &ticket, &account, &device_grant).await?;
        super::public_access::save(tonk, chain)
            .await
            .map_err(|error| JoinFailure::claim_failed(format!("space ticket: {error}")))?;
    }

    let remote_url = ticket.remote().to_string();
    let repository = mount_replica(tonk, &subject, Some(&remote_url), None)
        .await
        .map_err(|error| {
            JoinFailure::claim_failed(format!("failed to prepare the local replica: {error}"))
        })?;
    let branch = repository
        .branch(DEFAULT_BRANCH)
        .open()
        .perform(&tonk.operator)
        .await
        .map_err(|error| {
            JoinFailure::claim_failed(format!("failed to open the content branch: {error}"))
        })?;
    pull_upstream(tonk, &branch).await?;
    if move_content(tonk, &branch, &subject).await? {
        validate_content(&branch, &tonk.operator, &subject).await?;
    }

    tonk.reactor
        .refresh_branch(subject.repo_key(), DEFAULT_BRANCH, &tonk.operator)
        .await
        .map_err(|error| {
            JoinFailure::claim_failed(format!("failed to adopt the opened branch: {error}"))
        })?;
    adopt_waiting_views(tonk, &key).await;
    tonk.reactor.run_scheduled_polls(&tonk.operator).await;
    record_initialized_replica_in_profile(tonk, &subject)
        .await
        .map_err(|error| {
            JoinFailure::claim_failed(format!("failed to index the replica: {error}"))
        })?;
    log!("join: opened subject {subject} (key {key}) to read");
    Ok(JoinOutcome {
        key,
        subject,
        renewed: false,
    })
}

/// Hand the space just installed under `key` to the views that subscribed
/// to it while it was absent. A page opened at the space's address mounts
/// them before the join, and they wait in the reactor until something
/// acquires the branch: the join opened it through the repository, not the
/// reactor, and `Reactor::refresh_branch` reconciles only a branch the
/// reactor already holds. Acquiring it here adopts them and schedules their
/// poll, which the join's drain delivers, so the page needs no reload.
async fn adopt_waiting_views(tonk: &TonkState, key: &str) {
    if let Err(error) = tonk
        .reactor
        .repository(key)
        .branch(DEFAULT_BRANCH)
        .acquire(&tonk.operator)
        .await
    {
        log!("join: views waiting on '{key}' were not handed the space: {error}");
    }
    crate::router::session::stamp_waiting_sites(tonk, key).await;
}

/// Claim the ticket the space keeps for `account` and its public ticket
/// at once, and answer the account's when it has one: it carries what the
/// account was granted, where the public one grants only reads. With no
/// ticket for the account, the public ticket's answer stands, including
/// [`JoinFailure::private`] when there is none.
///
/// The account's ticket is claimed by this profile, on the account's
/// behalf: it signs as itself and presents `device_grant`, the account's
/// powerline to it, as the service's claim allows a holder's delegates.
/// No account key or passkey is needed.
async fn claim_space_ticket(
    tonk: &TonkState,
    public: &Ticket,
    account: &Did,
    device_grant: &DelegationChain,
) -> Result<DelegationChain, JoinFailure> {
    let (own, open) = futures_util::future::join(
        claim_account_ticket(tonk, public, account, device_grant),
        claim_public_ticket(public),
    )
    .await;
    match own {
        Ok(Some(chain)) => {
            log!("join: opened with the ticket kept for the account");
            Ok(chain)
        }
        Ok(None) => open,
        Err(failure) => {
            log!(
                "join: the account's ticket was not claimed ({}); using the public one",
                failure.kind().as_str()
            );
            open
        }
    }
}

/// The ticket `public`'s space keeps for `account`, claimed by this
/// profile with `device_grant` as its proof; `None` when it keeps none.
async fn claim_account_ticket(
    tonk: &TonkState,
    public: &Ticket,
    account: &Did,
    device_grant: &DelegationChain,
) -> Result<Option<DelegationChain>, JoinFailure> {
    let profile = tonk.profile.credential().signer().clone();
    let fetched = tonk_account::ticket::claim(
        public.remote(),
        profile,
        account,
        Some(device_grant),
        public.subject(),
    )
    .await
    .map_err(|error| match error {
        tonk_account::ticket::ClaimError::Refused(reason) => classify_authorization(&reason),
        _ => JoinFailure::unavailable("the account's ticket could not be fetched"),
    })?;
    let Some(bytes) = fetched else {
        return Ok(None);
    };
    accept_account_ticket(&bytes, public.subject(), account).map(Some)
}

/// `bytes` as the ticket `space` keeps for `account`: a delegation chain
/// on that space, made out to that account.
fn accept_account_ticket(
    bytes: &[u8],
    space: &Did,
    account: &Did,
) -> Result<DelegationChain, JoinFailure> {
    let chain = DelegationChain::try_from(bytes).map_err(|error| {
        JoinFailure::malformed(format!("the account's ticket is not a chain: {error}"))
    })?;
    if chain.subject() != Some(space) {
        return Err(JoinFailure::malformed(
            "the account's ticket grants another space",
        ));
    }
    if chain.audience() != account {
        return Err(JoinFailure::malformed(
            "the account's ticket was kept for another principal",
        ));
    }
    Ok(chain)
}

/// Claim the ticket a space keeps for the public principal, signed as
/// that principal, or [`JoinFailure::private`] when it keeps none.
async fn claim_public_ticket(ticket: &Ticket) -> Result<DelegationChain, JoinFailure> {
    let holder = ticket
        .holder()
        .await
        .map_err(|error| JoinFailure::claim_failed(format!("public key: {error}")))?;
    let holder_did = dialog_varsig::Principal::did(&holder);
    let fetched =
        tonk_account::ticket::claim(ticket.remote(), holder, &holder_did, None, ticket.subject())
            .await
            .map_err(|error| match error {
                tonk_account::ticket::ClaimError::Refused(reason) => {
                    classify_authorization(&reason)
                }
                _ => JoinFailure::unavailable("the space's public ticket could not be fetched"),
            })?
            .ok_or_else(|| JoinFailure::private("the space keeps no public ticket"))?;
    ticket
        .accept(&fetched)
        .await
        .map_err(|error| JoinFailure::malformed(format!("public ticket: {error}")))
}

/// Run the ordinary join pipeline for a browser-approved local-space link.
/// The wrapper keeps the join's private diagnostic type inside this module.
pub(crate) async fn join_for_local_space_link(
    tonk: &TonkState,
    url: &str,
    approved_subject: &Did,
) -> Result<JoinOutcome, TonkWorkerError> {
    let invite = parse_invite(url).await?;
    // Check consent before preparation can mint an account, and before the
    // join can save authority, membership, or a replica. Use this same parsed
    // invitation throughout so validation and mutation cannot name two spaces.
    if invite.subject() != approved_subject {
        return Err(TonkWorkerError::Forbidden(
            "local-space link invite names another space".into(),
        ));
    }
    let prepared = prepare_parsed_join(tonk, invite).await?;
    perform_join(tonk, prepared).await.map_err(Into::into)
}

/// Replace a browser-approved local-space join's invite authority with its
/// direct space-to-account prefix. The ordinary join needs the narrower invite
/// while pulling; the direct prefix is the durable ownership authority.
pub(crate) async fn save_local_space_root_authority(
    tonk: &TonkState,
    subject: &Did,
    chain: DelegationChain,
) -> Result<(), TonkWorkerError> {
    save_authority(tonk, subject, chain)
        .await
        .map_err(Into::into)
}

/// Parse the invite, verify it is addressed to this identity, and build
/// the candidate chain. Reads only, except that a device joining before
/// it has any account mints its onboarding account here.
async fn prepare_join(tonk: &TonkState, url: &str) -> Result<PreparedJoin, JoinFailure> {
    prepare_parsed_join(tonk, parse_invite(url).await?).await
}

pub(crate) async fn parse_invite(url: &str) -> Result<Invite, JoinFailure> {
    if let Some(ticket) = Ticket::parse_url(url)
        .map_err(|error| JoinFailure::malformed(format!("invite did not parse: {error}")))?
    {
        return claim_ticket(ticket).await;
    }
    Invite::parse_url(url)
        .await
        .map_err(|error| JoinFailure::malformed(format!("invite did not parse: {error}")))
}

/// Fetch the ticket a ticket link's space keeps for the link's key, and
/// read it as the open invite it is. From here a ticket link joins the
/// way an `access=` link does.
async fn claim_ticket(ticket: Ticket) -> Result<Invite, JoinFailure> {
    let holder = ticket
        .holder()
        .await
        .map_err(|error| JoinFailure::malformed(format!("ticket key: {error}")))?;
    let holder_did = dialog_varsig::Principal::did(&holder);
    let fetched =
        tonk_account::ticket::claim(ticket.remote(), holder, &holder_did, None, ticket.subject())
            .await
            .map_err(|error| match error {
                tonk_account::ticket::ClaimError::Refused(reason) => {
                    classify_authorization(&reason)
                }
                _ => JoinFailure::unavailable("the space's ticket could not be fetched"),
            })?;
    // The space no longer keeps a ticket for this link's key: it was
    // taken back, which withdraws the link as far as a newcomer goes.
    let Some(fetched) = fetched else {
        return Err(JoinFailure::revoked(
            "the space no longer holds this link's ticket",
        ));
    };
    ticket
        .redeem(&fetched)
        .await
        .map_err(|error| JoinFailure::malformed(format!("ticket did not redeem: {error}")))
}

async fn prepare_parsed_join(
    tonk: &TonkState,
    invite: Invite,
) -> Result<PreparedJoin, JoinFailure> {
    // Derived from the chain as parsed — a claim pushes a redelegation
    // and changes the leaf. Guaranteed `Some` by the `Invite` invariant
    // (the chain has a specific subject).
    let invitation = Invitation::from_chain(invite.invitation_chain())
        .expect("Invite invariant: chain has a specific subject");

    let open = matches!(&invite.audience, InviteAudience::Open { .. });
    let invitation_execution =
        InvitationExecution::new(&invitation, if open { "open" } else { "scoped" });
    let subject = invite.subject().clone();
    let key = subject.repo_key().to_owned();
    let remote_url = invite.remote_url.as_ref().map(url::Url::to_string);
    let revocation_url = invite.revocation_url.as_ref().map(url::Url::to_string);

    let existing = find_replica_for_subject(tonk, &subject)
        .await
        .map_err(|error| {
            JoinFailure::claim_failed(format!("failed to look up the local replica: {error}"))
        })?;
    // The membership terminates at this device's account, and the
    // account's grant to the device is what the proof walk composes the
    // claim onto. Both come from the same place, so a device cannot end
    // up holding a chain it cannot prove for.
    let (member, device_grant) = crate::router::account::current_account(tonk)
        .await
        .map_err(|error| {
            JoinFailure::claim_failed(format!("failed to resolve the joining account: {error}"))
        })?;

    // Audience: an open invite redelegates to whoever redeems it; a
    // targeted one only ever redeems for the DID it names.
    let claimed = invite.clone().claim(&member).await.map_err(|error| {
        if invite.is_expired() {
            JoinFailure::new(JoinFailureKind::Expired, "signed passlink deadline reached")
        } else if open {
            JoinFailure::claim_failed(format!("invite did not extend: {error}"))
        } else {
            JoinFailure::audience_mismatch(format!("invite is not for this account: {error}"))
        }
    })?;

    Ok(PreparedJoin {
        invite,
        invitation,
        invitation_execution,
        subject,
        key,
        member,
        chain: claimed.chain,
        device_grant,
        remote_url,
        revocation_url,
        existing,
    })
}

/// Perform a prepared join directly against the durable replica —
/// dialog's ordinary create-and-replicate flow, with the invite's chain
/// as the authority that makes the pull answerable.
///
/// There is no staging: the replica is mounted (hidden — no profile
/// `Replica` fact yet, so nothing is navigable), the candidate chain is
/// saved into the durable certificate store so the pull's forks can
/// prove with it, and then the join is plain dialog: pull (the remote
/// honouring the chain IS the authorization check), validate what it
/// served, commit the roster claim. Content-addressed blocks a failed
/// attempt hydrated are unobservable until a head references them, an
/// unindexed repository is invisible and resumable, and a candidate
/// chain the remote refused is inert authority that delegation pruning
/// reclaims — so a failure needs no rollback and leaves nothing a user
/// can see.
///
/// A renewal is the same flow on the already-mounted replica: the pull
/// is dialog's normal merge of the remote into the local head, which is
/// exactly what every later sync tick does.
async fn perform_join(
    tonk: &TonkState,
    prepared: PreparedJoin,
) -> Result<JoinOutcome, JoinFailure> {
    let repository = if prepared.installs_replica() {
        mount_replica(
            tonk,
            &prepared.subject,
            prepared.remote_url.as_deref(),
            prepared.revocation_url.as_deref(),
        )
        .await
        .map_err(|error| {
            JoinFailure::claim_failed(format!("failed to prepare the local replica: {error}"))
        })?
    } else {
        tonk.profile
            .space(prepared.key.as_str())
            .load()
            .perform(&tonk.operator)
            .await
            .map_err(|error| {
                JoinFailure::claim_failed(format!("failed to load the renewing replica: {error}"))
            })?
    };

    // The candidate authority, durable before the pull because the pull
    // is what exercises it: the proof walk composes the chain onto the
    // account's device grant out of the durable certificate store, and
    // the remote accepting or refusing the forks it signs is the
    // authorization verdict. Saving first is safe — idempotent at the
    // dialog layer, and a chain a failed attempt leaves behind is unused
    // authority that delegation pruning reclaims.
    for grant in [&prepared.device_grant, &prepared.chain] {
        tonk.profile
            .access()
            .save(UcanDelegation(grant.clone()))
            .perform(&tonk.operator)
            .await
            .map_err(|error| {
                JoinFailure::claim_failed(format!(
                    "failed to save the candidate authority: {error}"
                ))
            })?;
    }

    let branch = repository
        .branch(DEFAULT_BRANCH)
        .open()
        .perform(&tonk.operator)
        .await
        .map_err(|error| {
            JoinFailure::claim_failed(format!("failed to open the content branch: {error}"))
        })?;

    // A renewal stops proving through the earlier invite chains it
    // supersedes before the pull, so the pull exercises the new chain:
    // the proof walk's candidate order is not fixed, and a revoked earlier
    // chain it tried first would fail the renewal it was meant to repair.
    let superseded = if prepared.existing && !prepared.is_self_claim() {
        retract_superseded_hops(tonk, &prepared).await
    } else {
        Vec::new()
    };

    let authorized = async {
        if prepared.needs_remote_authorization() {
            pull_upstream(tonk, &branch).await?;
        }
        let moved = move_content(tonk, &branch, &prepared.subject).await?;
        if moved && prepared.needs_remote_authorization() {
            validate_content(&branch, &tonk.operator, &prepared.subject).await?;
        }
        Ok(moved)
    }
    .await;
    let moved = match authorized {
        Ok(moved) => moved,
        Err(failure) => {
            // The remote did not accept the new chain, so it supersedes
            // nothing: the member keeps proving the way it did before.
            restore_hops(tonk, superseded).await;
            return Err(failure);
        }
    };

    let reach = effective_command(prepared.chain.proofs().map(|hop| hop.command()))
        .map(ToString::to_string);
    // A read-only join mounts the remote and records it in the account below.
    // A roster commit would leave an unpushable local head on the content branch.
    let can_write = matches!(reach.as_deref(), Some("/" | "/use"));
    // Nothing is written into a space that stays as an earlier release wrote
    // it. Following the link again, once it is converted, records the claim.
    if can_write && moved {
        // Every claim, including a renewal, lands its roster/provenance/name
        // facts as an ordinary commit; the next sync tick pushes them. Nothing
        // holds other writers of this branch off meanwhile (a space's seeding
        // commits into it in the background), so a commit that loses the
        // head's race is computed again on the head that won.
        enum ClaimTry {
            Read(JoinFailure),
            Commit(dialog_repository::CommitError),
        }
        impl From<dialog_repository::CommitError> for ClaimTry {
            fn from(error: dialog_repository::CommitError) -> Self {
                Self::Commit(error)
            }
        }
        let admin = reach.as_deref() == Some("/");
        let (claimed, claiming) = (&branch, &prepared);
        claimed
            .transact(|transaction| async move {
                let (changes, _already_claimed) =
                    claim_changes(tonk, claimed, &tonk.operator, claiming, admin)
                        .await
                        .map_err(ClaimTry::Read)?;
                Ok::<_, ClaimTry>(transaction.assert(changes))
            })
            .perform(&tonk.operator)
            .await
            .map_err(|error| match error {
                ClaimTry::Read(failure) => failure,
                ClaimTry::Commit(error) => {
                    JoinFailure::claim_failed(format!("failed to commit the claim: {error}"))
                }
            })?;
    }

    // The reactor may hold a handle from an earlier attempt at this key;
    // the pull and commit moved the head underneath it. Leaving a stale
    // handle cached would wedge every later sync on this branch, so a
    // failure here fails the join rather than being logged past.
    tonk.reactor
        .refresh_branch(prepared.subject.repo_key(), DEFAULT_BRANCH, &tonk.operator)
        .await
        .map_err(|error| {
            JoinFailure::claim_failed(format!("failed to adopt the joined branch: {error}"))
        })?;
    adopt_waiting_views(tonk, &prepared.key).await;
    // Deliver the fresh snapshot the refresh scheduled for any
    // subscriptions the rebind carried over — a live view left waiting
    // for the next commit waits forever on a branch nothing edits.
    tonk.reactor.run_scheduled_polls(&tonk.operator).await;

    save_authority(tonk, &prepared.subject, prepared.chain.clone()).await?;
    // What came late and was refused before may be sent now.
    let content = tonk.reactor.repository(prepared.subject.repo_key());
    let content = content.branch(DEFAULT_BRANCH).acquire(&tonk.operator).await;
    if let Ok(session) = content {
        session.state.look_again();
    }
    tonk.sync_queue.readmit(&prepared.key);
    if can_write {
        retain_claim_authority(tonk, &prepared.key, &prepared.chain).await;
    }

    if prepared.installs_replica() {
        record_initialized_replica_in_profile(tonk, &prepared.subject)
            .await
            .map_err(|error| {
                JoinFailure::claim_failed(format!("failed to index the replica: {error}"))
            })?;
    }

    {
        // The account directory is how another of this account's
        // devices recovers this claim: alongside the membership
        // facts, record the mount configuration the invite carried,
        // or a fresh sign-in lists a space it can never mount.
        // Renewals record too. Best-effort, and strictly after the local
        // commit — the join is already complete.
        match invite_configuration(
            &prepared.subject,
            prepared.remote_url.as_deref(),
            prepared.revocation_url.as_deref(),
        ) {
            Ok(configuration) => {
                // A fresh install seeds the directory name from the
                // invite's advisory `name` so the Hub row is labeled
                // before content syncs; the mint-time name may be stale,
                // and the space's own record supersedes it once content
                // hydrates. A renewal seeds nothing — the directory
                // already carries a name at least as fresh as the link's.
                let seeded_name = if prepared.installs_replica() {
                    prepared.invite.space_name.as_deref()
                } else {
                    None
                };
                super::repository::record_space_mount(
                    tonk,
                    &prepared.subject,
                    &configuration,
                    seeded_name,
                )
                .await;
            }
            Err(error) => {
                log!("claimed space directory record skipped: {error}");
            }
        }
        // The membership hangs off the invite principal, so the
        // account keeps that principal's seed: at rotation it mints
        // `principal -> new root` itself instead of needing a fresh
        // invite. A targeted invite carries no seed and its chain is
        // rooted at the account already. Best-effort, like the
        // directory record above.
        if let InviteAudience::Open { seed } = &prepared.invite.audience {
            super::account_state::custody_seed(
                tonk,
                prepared.invite.chain.audience(),
                SeedKind::Invite,
                Zeroizing::new(*seed),
            )
            .await;
        }
    }

    log!(
        "join: committed subject {} (key {}, renewed {})",
        prepared.subject,
        prepared.key,
        prepared.existing
    );

    Ok(JoinOutcome {
        key: prepared.key,
        subject: prepared.subject,
        renewed: prepared.existing,
    })
}

/// Stop proving through the earlier invite chains a renewal replaces, and
/// return the hops it retracted so a refused renewal can restore them.
///
/// A member whose invite link was revoked claims a fresh one to get back
/// in, but still retains the revoked chain beside the new one. A refusal
/// can only make a device drop a revoked hop when it carries the signed
/// revocation, and revocations recorded before the access service kept
/// those documents carry none. So the renewal drops the earlier chain
/// itself rather than wait for a refusal that cannot prove it.
///
/// Only a hop that admits this member to this space is a candidate (its
/// audience is one of the accounts this device acts for, its subject the
/// space), and only the hop
/// itself is retracted: the chain above it is the inviter's, shared with
/// everything else that proves through the inviter. Retracting the hop
/// that lands on the account is enough, because a proof walk from the
/// device can no longer reach the revoked hop above it.
///
/// A candidate survives when dropping it could cost the member authority
/// the new chain does not give back:
///
/// - it is part of the new chain;
/// - the space itself issued it (the founder's root grant);
/// - the chain through it is wider than the new chain, as an admin's `/`
///   chain is: the chain's effective command is its narrowest, and an
///   invite's claim hop is itself `/`, so the hop's own command alone
///   cannot tell an invite from an admin grant;
/// - nothing above it is retained here, so its reach is unknown.
///
/// A still-valid parallel invite chain at the same reach is dropped too.
/// It cannot be told apart from one revoked without a document, and the
/// new chain grants the same authority. A new chain that expires
/// supersedes nothing: it would trade lasting access for bounded access.
///
/// Best-effort: a hop that is not retracted is the pre-existing state,
/// which the proof walk may still resolve past.
async fn retract_superseded_hops(
    tonk: &TonkState,
    prepared: &PreparedJoin,
) -> Vec<DelegationChain> {
    if prepared.chain.expiration().is_some() {
        return Vec::new();
    }
    let Some(reach) = effective_command(prepared.chain.proofs().map(|hop| hop.command())) else {
        return Vec::new();
    };
    // Read and retract through the operator's own access branch: the
    // proof walk caches chains against that handle's head, so a
    // retraction committed through any other handle leaves the cached
    // chain through the revoked hop in place for the pull.
    let branch = tonk.operator.state();
    if let Err(error) = branch.refresh(&tonk.operator).await {
        log!("join: earlier invite chains kept, the access branch did not refresh: {error}");
        return Vec::new();
    }
    // The accounts this device acts for: the one the new chain lands on,
    // and every account that granted this device. An earlier claim may
    // have landed on another of them (the onboarding account, before the
    // device was accredited to a passkey root), and the device still
    // proves through it.
    let mut accounts = vec![prepared.member.clone()];
    match branch
        .delegations()
        .issued_to(prepared.device_grant.audience().clone())
        .perform(&tonk.operator)
        .await
    {
        Ok(grants) => {
            for UcanDelegation(grant) in grants {
                if !accounts.contains(grant.issuer()) {
                    accounts.push(grant.issuer().clone());
                }
            }
        }
        Err(error) => {
            log!("join: only the current account's invite chains considered: {error}");
        }
    }
    let mut held = Vec::new();
    for account in accounts {
        match branch
            .delegations()
            .issued_to(account)
            .perform(&tonk.operator)
            .await
        {
            Ok(grants) => held.extend(grants),
            Err(error) => {
                log!("join: earlier invite chains kept, an account's grants did not read: {error}");
                return Vec::new();
            }
        }
    }

    let subject = dialog_ucan_core::subject::Subject::Specific(prepared.subject.clone());
    let mut superseded = Vec::new();
    for UcanDelegation(hop) in held {
        let (Some(cid), Some(certificate)) = (hop.proof_cids().first(), hop.proofs().next()) else {
            continue;
        };
        if prepared.chain.proof_cids().contains(cid)
            || *certificate.subject() != subject
            || *certificate.issuer() == prepared.subject
        {
            continue;
        }
        // The widest grant into the hop's issuer bounds what the hop can
        // carry; with none retained, its reach is unknown and it stays.
        let above = branch
            .delegations()
            .issued_to(certificate.issuer().clone())
            .perform(&tonk.operator)
            .await
            .unwrap_or_default();
        let Some(widest) = above
            .iter()
            .filter_map(|UcanDelegation(parent)| parent.proofs().next())
            .filter(|parent| *parent.subject() == subject)
            .map(|parent| parent.command())
            .min_by_key(|command| command.segments().len())
        else {
            continue;
        };
        if effective_command([widest, certificate.command()]) != Some(reach) {
            continue;
        }
        match retract_hop(tonk, &hop).await {
            Ok(()) => superseded.push(hop),
            Err(error) => log!("join: an earlier invite hop was not retracted: {error}"),
        }
    }
    if !superseded.is_empty() {
        log!(
            "join: renewal of {} retracted {} earlier invite hop(s)",
            prepared.subject,
            superseded.len()
        );
    }
    superseded
}

/// Retract one hop from the operator's access branch, refreshing and
/// retrying when another writer moved the head first, as the access
/// branch's own retain does.
async fn retract_hop(tonk: &TonkState, hop: &DelegationChain) -> Result<(), String> {
    const RETRY_LIMIT: usize = 3;

    let branch = tonk.operator.state();
    let mut attempt = 0;
    loop {
        branch
            .refresh(&tonk.operator)
            .await
            .map_err(|error| format!("refresh before retract: {error}"))?;
        match branch
            .delegations()
            .retract(UcanDelegation(hop.clone()))
            .perform(&tonk.operator)
            .await
        {
            Ok(_) => return Ok(()),
            Err(dialog_repository::CommitError::Publish(
                dialog_repository::PublishError::VersionMismatch { .. },
            )) if attempt < RETRY_LIMIT => attempt += 1,
            Err(error) => return Err(format!("retract: {error}")),
        }
    }
}

/// The narrowest command along a chain: what the chain actually grants,
/// since each hop can only attenuate the one above it.
fn effective_command<'a>(
    commands: impl IntoIterator<Item = &'a dialog_ucan_core::command::Command>,
) -> Option<&'a dialog_ucan_core::command::Command> {
    commands
        .into_iter()
        .max_by_key(|command| command.segments().len())
}

/// Retain again the hops a refused renewal retracted. Best-effort, like
/// the retraction: a hop that is not restored was superseded by a chain
/// the remote refused, and the next claim of a link retains a fresh one.
async fn restore_hops(tonk: &TonkState, hops: Vec<DelegationChain>) {
    for hop in hops {
        if let Err(error) = tonk
            .profile
            .access()
            .save(UcanDelegation(hop))
            .perform(&tonk.operator)
            .await
        {
            log!("join: an earlier invite hop was not restored: {error}");
        }
    }
}

/// Retain the claimed chain into the space's content branch, so the hop
/// that admits this member is provable from the space itself.
///
/// The invite hop is already there (the inviter retained it at mint);
/// what an open invite adds at claim time is the hop from the invite's
/// ephemeral audience to this member, and without it the space knows
/// this member only through the invite everyone else also came in
/// through. An admin removing one member needs that member's own hop:
/// revoking the shared invite hop would remove everyone who used it.
///
/// Best-effort: the join is complete once the authority is saved
/// locally, and a member whose hop did not land here is still a member,
/// just not individually removable until it does.
pub(super) async fn retain_claim_authority(tonk: &TonkState, key: &str, chain: &DelegationChain) {
    let session = match tonk
        .reactor
        .repository(key)
        .branch(DEFAULT_BRANCH)
        .acquire(&tonk.operator)
        .await
    {
        Ok(session) => session,
        Err(error) => {
            log!("claimed chain not retained on '{key}': {error}");
            return;
        }
    };
    if let Err(error) = session
        .handle()
        .delegations()
        .retain(UcanDelegation(chain.clone()))
        .perform(&tonk.operator)
        .await
    {
        log!("claimed chain not retained on '{key}': {error}");
    }
}

/// Save the authority this join accepted into the durable certificate
/// store.
///
/// Idempotent at the dialog layer — re-saving the same chain is a no-op,
/// re-saving an extended one adds a fresh proof. Either way the
/// recipient's effective access can only grow, never shrink, by joining.
///
async fn save_authority(
    tonk: &TonkState,
    subject: &Did,
    chain: DelegationChain,
) -> Result<(), JoinFailure> {
    let prefix_bytes = chain.to_bytes().map_err(|error| {
        JoinFailure::claim_failed(format!(
            "failed to serialize the accepted authority: {error}"
        ))
    })?;
    tonk.profile
        .access()
        .save(UcanDelegation(chain))
        .perform(&tonk.operator)
        .await
        .map_err(|error| {
            JoinFailure::claim_failed(format!("failed to save the accepted authority: {error}"))
        })?;
    tonk.profile
        .secrets()
        .site(format!("{SPACE_ROOT_SITE_PREFIX}{subject}"))
        .save(prefix_bytes)
        .perform(&tonk.profile)
        .await
        .map_err(|error| {
            JoinFailure::claim_failed(format!(
                "failed to persist the accepted root prefix: {error}"
            ))
        })?;
    Ok(())
}

/// Pull the branch from its upstream and classify what the remote said.
///
/// The typed service response survives the pull's error chain, so a
/// revoked credential is separated from an unreachable service without
/// reading either one's body.
///
/// A space that is here already and waits for its person to have it converted
/// is not pulled ([`dialog_reactor::BranchReference::may_sync`]). The remote is
/// still asked for its head, which exercises the link's access as a pull does.
async fn pull_upstream(tonk: &TonkState, branch: &Branch) -> Result<(), JoinFailure> {
    let joined = tonk.reactor.repository(branch.of().repo_key());
    let joined = joined.branch(DEFAULT_BRANCH);
    match joined.may_sync(&tonk.operator).await {
        Ok(()) => {
            let pull = branch.pull(dialog_repository::Download::MinimalRanges);
            let pulled = pull.perform(&tonk.operator).await;
            pulled.map(drop).map_err(|error| classify_pull(&error))
        }
        Err(ReactorError::Held { .. }) => {
            let fetched = branch.fetch().perform(&tonk.operator).await;
            let heads = fetched.map_err(|error| classify_pull(&error))?;
            // A fetch answers what is there, also where it can't be read.
            let mut heads = heads.iter().filter_map(|fetched| fetched.revision.as_ref());
            heads
                .try_for_each(|head| head.readable())
                .map_err(|error| classify_pull(&error))
        }
        Err(error) => Err(JoinFailure::claim_failed(error.to_string())),
    }
}

fn classify_pull(error: &(dyn std::error::Error + 'static)) -> JoinFailure {
    if tonk_worker_api::is_newer_format(error) {
        return JoinFailure::new(
            JoinFailureKind::Outdated,
            format!("the space is in a newer format: {error}"),
        );
    }
    // The typed reasons survive the pull's error chain (dialog carries
    // `AuthorizeError` / `Rejection` intact from the service boundary),
    // so classification is a match, not a code-table lookup.
    if let Some(authorization) = crate::router::sync::authorization_reason(error) {
        return classify_authorization(authorization);
    }
    if let Some(rejection) = crate::router::sync::rejection_reason(error) {
        return JoinFailure::unavailable(format!("remote answered: {rejection}"));
    }
    JoinFailure::unavailable("the remote could not be reached")
}

/// Map one authorization verdict to the failure the user is shown.
///
/// Split from [`classify_pull`] so it can be tested without building a
/// `PullError`: the mapping is the part that decides what the page says,
/// and one arm landing in the wrong bucket is invisible until someone
/// reads a log.
fn classify_authorization(authorization: &AuthorizeError) -> JoinFailure {
    match authorization {
        AuthorizeError::Expired { .. } => {
            JoinFailure::new(JoinFailureKind::Expired, "remote access has expired")
        }
        AuthorizeError::Revoked { .. } => JoinFailure::revoked("remote access has been revoked"),
        AuthorizeError::InvalidAudience { .. } | AuthorizeError::UnprovenSubject { .. } => {
            JoinFailure::audience_mismatch(format!("remote refused: {authorization}"))
        }
        AuthorizeError::Unavailable { .. } | AuthorizeError::UnavailableProof { .. } => {
            JoinFailure::unavailable(format!("remote answered: {authorization}"))
        }
        // The chain proved out and the remote evaluated it; either a
        // policy predicate on the delegation said no, or the remote
        // declined to serve the subject at all. Nothing on this device
        // is wrong, so `claim-failed` — which says the local claim
        // broke, and reads as "Tonk could not join this space" — pointed
        // the user at the wrong thing entirely.
        AuthorizeError::PolicyViolation { .. } | AuthorizeError::Declined { .. } => {
            JoinFailure::refused(format!("remote refused: {authorization}"))
        }
        _ => JoinFailure::claim_failed(format!("remote refused: {authorization}")),
    }
}

/// Have the content a join pulled into `branch` moved to this release where
/// an earlier one wrote it, before it is read or written. `false` where that
/// waits, for a person ([`ReactorError::Held`]) or for access to a server that takes it
/// ([`ReactorError::Waits`]): the space is left as it is, and its page says so.
async fn move_content(
    tonk: &TonkState,
    branch: &Branch,
    subject: &Did,
) -> Result<bool, JoinFailure> {
    let key = subject.repo_key();
    let failed = |what: &str, error: String| {
        JoinFailure::claim_failed(format!("failed to {what} the pulled branch: {error}"))
    };
    // The page may have made the reactor open this branch while it had no
    // head. That handle would answer that nothing needs moving, so it takes
    // the pulled head first.
    tonk.reactor
        .refresh_branch(key, DEFAULT_BRANCH, &tonk.operator)
        .await
        .map_err(|error| failed("adopt", error.to_string()))?;
    let content = tonk.reactor.repository(key).branch(DEFAULT_BRANCH);
    let session = content.acquire(&tonk.operator).await;
    let session = session.map_err(|error| failed("open", error.to_string()))?;
    session.state.retry_migration();
    match super::query::move_once(tonk, content).await {
        Ok(_) => {}
        // Who joins to read can't send a move, and is shown what is here. A
        // server that was lost fails the join, which is made again then.
        Err(
            ReactorError::Held { .. }
            | ReactorError::Waits { refused: true, .. }
            | ReactorError::Paused,
        ) => return Ok(false),
        Err(error @ ReactorError::NewerFormat { .. }) => return Err(classify_pull(&error)),
        Err(error) => return Err(failed("migrate", error.to_string())),
    }
    // It was moved through the reactor's handle, and this one still holds the
    // head as pulled.
    branch
        .refresh(&tonk.operator)
        .await
        .map_err(|error| failed("read", error.to_string()))?;
    Ok(true)
}

/// Check that a branch carries what navigating into the space needs: the
/// repository's own identity and name, and the `tonk/space` model the
/// space route mounts.
///
/// Without this a join can finish against a branch that has no view and
/// drop the recipient on "Model not found" — a durable, unusable
/// replica. Only content that resolves both is accepted.
async fn validate_content<Env: BranchEnv>(
    branch: &Branch,
    env: &Env,
    subject: &Did,
) -> Result<(), JoinFailure> {
    let names: Vec<RepositoryName> = branch
        .query()
        .select(Query::<RepositoryName> {
            this: Term::var("this"),
            name: Term::var("name"),
        })
        .perform(env)
        .try_vec()
        .await
        .map_err(|error| {
            JoinFailure::unavailable(format!("repository identity did not resolve: {error:?}"))
        })?;
    if !names.iter().any(|row| row.this == subject.this()) {
        return Err(JoinFailure::unavailable(
            "the space has no repository identity yet",
        ));
    }

    let bookmark: Entity = format!("id:{SPACE_MODEL_NAME}")
        .parse()
        .map_err(|error| JoinFailure::claim_failed(format!("bad model bookmark: {error}")))?;
    let referent = first_value(branch, env, bookmark, NAME_REFERENT)
        .await?
        .ok_or_else(|| JoinFailure::unavailable("the space model name does not resolve"))?;
    let Value::Entity(model) = referent else {
        return Err(JoinFailure::unavailable(
            "the space model name resolves to a non-entity",
        ));
    };
    if first_value(branch, env, model, CONCEPT_MARKER)
        .await?
        .is_none()
    {
        return Err(JoinFailure::unavailable(
            "the space model is not a concept on this branch",
        ));
    }
    Ok(())
}

/// Read one raw claim off a branch, or `None` when the entity carries no
/// such attribute.
async fn first_value<Env: BranchEnv>(
    branch: &Branch,
    env: &Env,
    entity: Entity,
    attribute: &str,
) -> Result<Option<Value>, JoinFailure> {
    let attribute: Relation = attribute
        .parse()
        .map_err(|error| JoinFailure::claim_failed(format!("bad validation attribute: {error}")))?;
    let claims = branch
        .claims()
        .select(Selector::new().of(entity).the(attribute))
        .perform(env)
        .await
        .map_err(|error| {
            JoinFailure::unavailable(format!("staged content did not read back: {error}"))
        })?;
    futures_util::pin_mut!(claims);
    match claims.next().await {
        None => Ok(None),
        Some(Ok(artifact)) => match artifact.value() {
            Ok(value) => Ok(Some(value)),
            Err(error) => Err(JoinFailure::unavailable(format!(
                "staged content did not decode: {error}"
            ))),
        },
        Some(Err(error)) => Err(JoinFailure::unavailable(format!(
            "staged content did not decode: {error}"
        ))),
    }
}

fn membership_has_name(names: &[MemberName], membership: &Membership) -> bool {
    names.iter().any(|name| name.this == *membership.this())
}

/// Decide which roster facts a claimed invite adds to a repository's
/// content branch, and pack them into one batch either transaction
/// builder can absorb.
///
/// The facts: the invitation itself (idempotent when the minter already
/// wrote it; self-healing when the invite predates invitation records),
/// the claimer's membership, their display name when the membership is
/// unnamed, a `member` role, and — first-wins — the `InvitedVia`
/// provenance stamp.
///
/// The content branch (not meta) because it's the synced, shared branch:
/// every member pulls it, so the roster converges across the space. A
/// roster on the device-local meta branch would only ever show the
/// claimer's own row.
///
/// First-wins: provenance answers "how did this member first get in", so
/// an existing stamp is never overwritten by a later claim (`invitation`
/// is cardinality-one and a re-assert would silently replace the
/// original inviter). Self-claims (the claimer minted the invitation)
/// are not provenance and are skipped. Role is first-wins too — `role`
/// is cardinality-one, so blindly stamping `member` would demote a
/// founder who reclaims their own invite.
///
/// Generic over the environment so a staged branch and the reactor's
/// cached durable handle take the same path: a new replica's roster is
/// part of the revision that gets installed, and a renewal's is a commit
/// on the branch it already has.
async fn claim_changes<Env: BranchEnv>(
    tonk: &TonkState,
    branch: &Branch,
    env: &Env,
    claiming: &PreparedJoin,
    admin: bool,
) -> Result<(Changes, bool), JoinFailure> {
    let PreparedJoin {
        invitation,
        invitation_execution,
        member,
        subject,
        ..
    } = claiming;
    let membership = Membership::new(member.clone(), subject.clone());

    // The three roster reads land in three separate index regions, and on
    // a staged (network-backed) branch each one descends the tree cold —
    // paying its round trips in full. Run them concurrently so a join
    // pays one descent of latency instead of three back to back; the
    // reads are independent and read-only, so ordering carries nothing.
    // On the already-claimed early return below the role/name results go
    // unused — that is the renewal re-claim path, where the staged branch
    // was seeded from the local head and the extra reads are warm.
    let stamps_read = async {
        branch
            .query()
            .select(Query::<InvitedVia> {
                this: Term::var("this"),
                invitation: Term::var("invitation"),
            })
            .perform(env)
            .try_vec()
            .await
            .map_err(|error| {
                JoinFailure::claim_failed(format!("invited-via query failed: {error:?}"))
            })
    };
    let roles_read = async {
        branch
            .query()
            .select(Query::<MemberRole> {
                this: Term::var("this"),
                role: Term::var("role"),
            })
            .perform(env)
            .try_vec()
            .await
            .map_err(|error| {
                JoinFailure::claim_failed(format!("member-role query failed: {error:?}"))
            })
    };
    // Guard the name too: a linked device may resolve a different local
    // display name, but a later sequential join must not overwrite an
    // existing roster rename. This read-then-write guard is intentionally
    // not a linearizable first-writer lock for concurrent claims.
    let names_read = async {
        branch
            .query()
            .select(Query::<MemberName> {
                this: Term::var("this"),
                name: Term::var("name"),
            })
            .perform(env)
            .try_vec()
            .await
            .map_err(|error| {
                JoinFailure::claim_failed(format!("member-name query failed: {error:?}"))
            })
    };
    let (stamps, roles, names): (Vec<InvitedVia>, Vec<MemberRole>, Vec<MemberName>) =
        futures_util::try_join!(stamps_read, roles_read, names_read)?;

    let already_stamped = stamps.iter().any(|stamp| stamp.this == *membership.this());
    let already_claimed = stamps
        .iter()
        .any(|stamp| stamp.this == *membership.this() && stamp.invitation.0 == *invitation.this());
    if already_claimed {
        return Ok((Changes::new(), true));
    }

    let already_roled = roles.iter().any(|role| role.this == *membership.this());
    let already_named = membership_has_name(&names, &membership);

    // A member claiming their own invite is not provenance.
    let self_invite = invitation.inviter.0 == member.this();

    let mut changes = Changes::new();
    invitation.clone().assert(&mut changes);
    invitation_execution.clone().assert(&mut changes);
    membership.clone().assert(&mut changes);
    if !already_named {
        let display_name = crate::router::profile_name::resolve_display_name(tonk).await;
        MemberName::new(membership.this().clone(), display_name).assert(&mut changes);
    }
    if !already_roled {
        let role = if admin {
            MemberRole::admin(membership.this().clone())
        } else {
            MemberRole::member(membership.this().clone())
        };
        role.assert(&mut changes);
    }
    if !already_stamped && !self_invite {
        InvitedVia::new(membership.this().clone(), invitation.this().clone()).assert(&mut changes);
    }
    Ok((changes, already_claimed))
}

/// Prepare a local verifier-only replica for `subject` under its DID and
/// configure its remote/branch, without making it visible.
///
/// Hidden on purpose: this writes the repository's own meta branch but
/// no profile `Replica` fact, so the repository exists in storage and
/// stays out of the Hub until the caller commits its visibility
/// ([`record_initialized_replica_in_profile`]). That split is what lets
/// content be installed and verified before the recipient can navigate
/// to it. Local DID == `subject` DID, so `Replica.this`
/// (`hash(profile, subject)`) and the sigil glyph converge across every
/// recipient of the same space.
///
/// Resumable: an attempt that installed content and then failed before
/// the visibility commit leaves an unindexed repository behind, so a
/// retry loads it rather than failing on a duplicate create.
pub(crate) async fn mount_replica(
    tonk: &TonkState,
    subject: &Did,
    remote_url: Option<&str>,
    revocation_url: Option<&str>,
) -> Result<Repository<Credential>, TonkWorkerError> {
    let key = subject.repo_key().to_owned();
    if super::account_state::is_account_key(tonk, &key).await {
        return Err(TonkWorkerError::Forbidden(
            "account system repository cannot be joined as a user space".to_string(),
        ));
    }

    // Create a verifier-only credential keyed to the subject DID, then
    // mount it as a local replica at the routing key (so path ==
    // identity). An earlier attempt may already have done this.
    let repository = match tonk
        .profile
        .space(key.as_str())
        .load()
        .perform(&tonk.operator)
        .await
    {
        Ok(repository) => repository,
        Err(_) => {
            let space_credential = tonk_account::peer::mount_verifier(
                tonk.profile.storage(),
                tonk.registry.space_location(&key),
                subject,
            )
            .await
            .map_err(|e| {
                TonkWorkerError::Internal(format!("failed to create local replica '{key}': {e}"))
            })?;
            Repository::from(space_credential)
        }
    };

    let configuration = invite_configuration(subject, remote_url, revocation_url)?;
    finish_mount(tonk, &repository, &key, configuration).await?;
    Ok(repository)
}

/// The repository configuration an invite describes: a single `main`
/// branch, plus an `origin` remote tracking the invite's/space's access
/// service if one was attached — mirroring what
/// `PUT /api/repository/{name}` writes.
fn invite_configuration(
    subject: &Did,
    remote_url: Option<&str>,
    revocation_url: Option<&str>,
) -> Result<RepositoryConfiguration, TonkWorkerError> {
    let mut configuration = RepositoryConfiguration::default();
    if let Some(url) = remote_url {
        let address = SiteAddress::from(UcanAddress::new(url));
        let mut remote = RemoteConfiguration::new(address).subject(subject.clone());
        if let Some(relay) = revocation_url {
            remote = remote.revocation_url(url::Url::parse(relay).map_err(|error| {
                TonkWorkerError::Router(format!(
                    "invite revocation relay is not a valid URL: {error}"
                ))
            })?);
        }
        configuration = configuration.remote(DEFAULT_REMOTE, remote).branch(
            DEFAULT_BRANCH,
            BranchConfiguration {
                upstream: Some(UpstreamConfiguration::new(DEFAULT_REMOTE, DEFAULT_BRANCH)),
                revision: None,
            },
        );
    } else {
        configuration = configuration.branch(DEFAULT_BRANCH, BranchConfiguration::default());
    }
    Ok(configuration)
}

/// Mount a space with a full, caller-supplied configuration — the
/// directory-adoption entry point, where the configuration is rebuilt
/// from account-DB facts and applied verbatim so a non-default setup
/// replicates identically.
pub(crate) async fn mount_replica_with_configuration(
    tonk: &TonkState,
    subject: &Did,
    configuration: RepositoryConfiguration,
) -> Result<Repository<Credential>, TonkWorkerError> {
    let _admission_mutation = tonk.admission.mutation(subject.as_str());
    let key = subject.repo_key().to_owned();
    if super::account_state::is_account_key(tonk, &key).await {
        return Err(TonkWorkerError::Forbidden(
            "account system repository cannot be mounted as a user space".to_string(),
        ));
    }
    let repository = match tonk
        .profile
        .space(key.as_str())
        .load()
        .perform(&tonk.operator)
        .await
    {
        Ok(repository) => repository,
        Err(_) => {
            let space_credential = tonk_account::peer::mount_verifier(
                tonk.profile.storage(),
                tonk.registry.space_location(&key),
                subject,
            )
            .await
            .map_err(|e| {
                TonkWorkerError::Internal(format!("failed to create local replica '{key}': {e}"))
            })?;
            Repository::from(space_credential)
        }
    };
    finish_mount(tonk, &repository, &key, configuration).await?;
    Ok(repository)
}

/// The shared tail of every mount: record the local meta from the
/// configuration. No display name to seed — a joined/adopted repo's
/// name lives in the shared content branch and arrives over the pull;
/// the helper only uses the name for log context, so the routing key
/// stands in.
async fn finish_mount(
    tonk: &TonkState,
    repository: &Repository<Credential>,
    key: &str,
    configuration: RepositoryConfiguration,
) -> Result<(), TonkWorkerError> {
    record_replica_local_meta(tonk, repository, key, &configuration).await?;
    Ok(())
}

/// Check whether the active profile already holds a replica for the
/// given subject DID. Returns `Ok(true)` when one exists.
///
/// The replica is a name-less membership index, so this only tests
/// existence — the recipient's chosen join name does not flow into it
/// (the name lives in the synced repository's own `tonk/repository`).
pub(crate) async fn find_replica_for_subject(
    tonk: &TonkState,
    subject: &Did,
) -> Result<bool, TonkWorkerError> {
    let profile_meta = tonk
        .reactor
        .profile_repository()
        .branch(&tonk.active_branch)
        .acquire(&tonk.operator)
        .await
        .map_err(|e| {
            TonkWorkerError::Internal(format!("failed to open profile meta branch: {e}"))
        })?;

    let rows: Vec<Replica> = profile_meta
        .handle()
        .query()
        .select(Query::<Replica> {
            this: Term::var("this"),
            subject: Term::from(tonk_schema::domain::replica::Subject(subject.this())),
            profile: Term::from(tonk_schema::domain::replica::Profile(
                tonk.profile.did().this(),
            )),
            kind: Term::from(Replica::repository_kind()),
        })
        .perform(&tonk.operator)
        .try_vec()
        .await
        .map_err(|e| {
            TonkWorkerError::Internal(format!("replica query on profile meta failed: {e:?}"))
        })?;

    Ok(!rows.is_empty())
}

/// The fixed entity the in-flight join status lives at. Both the handler
/// (writes overlay status) and the `/join` view (`entity=tonk:join/status`)
/// agree on this URI, so there's no per-attempt id to thread.
const JOIN_STATUS_URI: &str = "tonk:join/status";

/// Run the [`Join`] command.
///
/// `<page-mount onmount=tonk/join>` on the `/join` view fires the command
/// with the full page URL in the event detail. This provider runs the same
/// join operation the HTTP routes do and drives the overlay-only
/// `tonk:join/status` (pending → failed, or retract + navigate on
/// success) on the profile meta branch — the branch the `/join` view
/// subscribes to.
///
/// [`Join`]: tonk_schema::command::Join
#[dialog_capability::provider]
impl dialog_capability::Provider<tonk_schema::command::Join> for crate::router::CommandEnv {
    async fn execute(
        &self,
        command: tonk_schema::command::Join,
    ) -> tonk_schema::invocation::Outcome {
        // A short link (`/@/{hash}#seed`) resolves to the long form
        // first. The deep-link flow never needed this — the BROWSER
        // follows the 301 (with fragment inheritance) before the /join
        // view mounts — but a PASTED short link reaches the worker
        // verbatim, and without resolution it carries no `access=` and
        // would silently read as a bare visit. Mirrors the CLI's claim.
        //
        // A link from another host arrives carried, as `/join/{link}`
        // (see `tonk_invite::join_address`): it is the link that joins,
        // while the page it runs on is still this host's `/join`.
        let page = command.url;
        let carried = tonk_invite::join_address::carried(&page);
        let mut link = carried.clone().unwrap_or_else(|| page.clone());
        if tonk_invite::shortcut::is_shortcut(&link) {
            match resolve_shortcut(&link).await {
                Ok(resolved) => link = resolved,
                Err(error) => log!("join: short link did not resolve: {error}"),
            }
        }
        // The page decides where a join lands; without a carried link it is
        // the link itself, resolved.
        let page = if carried.is_some() {
            page
        } else {
            link.clone()
        };
        // A bare /join is the page a link is pasted into, and a space's own
        // page says the space is private: both stay where they are, without
        // requesting custody. A space's page mounts the join where this
        // device holds no replica of it: a ticket link opens where it
        // points, and the bare address opens the space for whoever can read
        // it. Anything under `/join/` is an attempt whatever it holds, so
        // one that is no link fails with its reason rather than passing for
        // an empty visit.
        let attempt = carried.is_some()
            || carries_link_path(&page)
            || carries_invite(&link)
            || is_bare_space_address(&link);
        if !attempt {
            if !is_space_address(&link) && !is_paste_page(&link) {
                crate::router::navigate::notify_navigate(self.client(), "/");
            }
            // A visit with no link to redeem is not a failed join.
            return tonk_schema::invocation::Done::nothing();
        }
        run_join(self, &page, link).await
    }
}

/// Resolve a short invite link to the long form it redirects to,
/// re-attaching the fragment the way a browser would (RFC 7231 fragment
/// inheritance — the seed rides the pasted string, never the wire).
///
/// The service worker fetch follows the redirect and reports where it
/// landed; `redirected` distinguishes a real shortcut from a host that
/// answered the probe with content.
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
pub(crate) async fn resolve_shortcut(short_url: &str) -> Result<String, String> {
    use wasm_bindgen::JsCast;
    use wasm_bindgen_futures::JsFuture;
    use web_sys::Response;

    // HEAD, not GET: the landing URL is the whole answer, so there is
    // no reason to download the app shell behind it (the same choice
    // `<tonk-invite-link>` documents).
    let init = web_sys::RequestInit::new();
    init.set_method("HEAD");
    let request = web_sys::Request::new_with_str_and_init(short_url, &init)
        .map_err(|error| format!("short link request: {error:?}"))?;
    let global: web_sys::ServiceWorkerGlobalScope = js_sys::global()
        .dyn_into()
        .map_err(|_| "not in a service-worker scope".to_owned())?;
    let response: Response = JsFuture::from(global.fetch_with_request(&request))
        .await
        .and_then(|value| value.dyn_into())
        .map_err(|error| format!("short link fetch: {error:?}"))?;
    if !response.redirected() {
        return Err(format!(
            "the short link did not redirect (HTTP {})",
            response.status()
        ));
    }
    tonk_invite::shortcut::resolve_location(short_url, &response.url())
        .map_err(|error| error.to_string())
}

/// Native resolution: fetch without following, read `Location`, resolve
/// against the short link. Mirrors the CLI's `resolve_shortcut`.
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
pub(crate) async fn resolve_shortcut(short_url: &str) -> Result<String, String> {
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|error| format!("short link client: {error}"))?;
    let response = client
        .head(short_url)
        .send()
        .await
        .map_err(|error| format!("short link fetch: {error}"))?;
    if !response.status().is_redirection() {
        return Err(format!(
            "the short link did not redirect (HTTP {})",
            response.status()
        ));
    }
    let location = response
        .headers()
        .get(reqwest::header::LOCATION)
        .and_then(|value| value.to_str().ok())
        .ok_or_else(|| "the short link redirect carries no Location".to_owned())?;
    tonk_invite::shortcut::resolve_location(short_url, location).map_err(|error| error.to_string())
}

/// Whether a URL carries an invite at all.
///
/// On `/join` the delegation chain rides in `access`, so its presence is
/// what separates "redeem this" from a bare /join visit that returns
/// home. Deliberately a query test and not a parse: a malformed or
/// truncated invite IS an attempt and must still fail loudly with its
/// reason, rather than being silently treated as an empty visit.
///
/// A ticket link is a space's address with a seed for a fragment (see
/// [`Ticket`]); the same address without one is just the space.
fn carries_invite(url: &str) -> bool {
    url::Url::parse(url).is_ok_and(|parsed| {
        parsed
            .query_pairs()
            .any(|(key, value)| key == "access" && !value.is_empty())
    }) || matches!(Ticket::parse_url(url), Ok(Some(_)))
}

/// Whether a URL is the bare `/join` page, where a link is pasted.
fn is_paste_page(url: &str) -> bool {
    url::Url::parse(url).is_ok_and(|parsed| matches!(parsed.path(), "/join" | "/join/"))
}

/// Whether a URL has anything after `/join/`: an attempt to carry a link,
/// even one that does not read as a link (see `tonk_invite::join_address`).
fn carries_link_path(url: &str) -> bool {
    url::Url::parse(url).is_ok_and(|parsed| {
        parsed
            .path()
            .strip_prefix("/join/")
            .is_some_and(|rest| !rest.is_empty())
    })
}

/// Whether a URL is a space's own page, `/space/...`: where a join is
/// mounted to pick up a ticket link, and where finding none is no
/// reason to leave.
fn is_space_address(url: &str) -> bool {
    url::Url::parse(url).is_ok_and(|parsed| parsed.path().starts_with("/space/"))
}

/// Whether a URL is a space's address (its root or any route of it) with
/// no ticket beside it: a visit,
/// which opens the space if it is readable and otherwise leaves the page
/// to say it is private.
fn is_bare_space_address(url: &str) -> bool {
    matches!(Ticket::public_for_url(url), Ok(Some(_)))
}

/// Whether `url` is a space's own address, bare or as a ticket link: the
/// page a join from it runs on is already that space's page.
fn opens_in_place(url: &str) -> bool {
    matches!(Ticket::parse_url(url), Ok(Some(_))) || is_bare_space_address(url)
}

/// Where the page goes once a join from `page` succeeds into the space
/// whose root is `space`.
#[derive(Debug, PartialEq, Eq)]
enum AfterJoin {
    /// The page is already the space's: it stays on the route it shows.
    Stay,
    /// The page is the space's, but its address carries a ticket's seed:
    /// the same route without it takes its place in the history.
    ReplaceRoute(String),
    /// The join ran elsewhere (`/join`, another host's link): go to the
    /// space.
    Navigate(String),
}

/// A space's own address (bare, a ticket link, or any route under
/// either) is already the page the join ran on, whether the join
/// installed the space (its views, mounted while it was absent, were
/// handed it by `adopt_waiting_views`) or found it here. Either way the
/// page keeps the route it was opened at: sending it to the space's root
/// would drop a page someone linked to, such as `/space/{did}/notebook/…`.
fn after_join(page: &str, space: &str) -> AfterJoin {
    if !opens_in_place(page) {
        return AfterJoin::Navigate(space.to_owned());
    }
    if !matches!(Ticket::parse_url(page), Ok(Some(_))) {
        return AfterJoin::Stay;
    }
    match url::Url::parse(page) {
        Ok(parsed) => AfterJoin::ReplaceRoute(parsed.path().to_owned()),
        Err(_) => AfterJoin::ReplaceRoute(space.to_owned()),
    }
}

/// Drop this join's own overlay facts, and only those (scoped clear).
///
/// The branch overlay is SHARED: the tab's `:tonk/site` facts (path,
/// route, concept) live there too, and they are what every view on the
/// page resolves through. A blanket `clear_overlay()` therefore wiped
/// the site out from under the page on every `/join` mount — the site
/// display lost its entity, fell back to its pending spinner, and
/// nothing downstream ever rendered. Scope the clear to the join's own
/// entities, exactly as the site re-stamp does with its own.
fn clear_join_overlay(session: &dialog_reactor::BranchSession, status: &dialog_corpus::Entity) {
    let status = status.clone();
    session
        .state
        .retain_overlay_entities(move |overlaid| retains_overlay_entity(overlaid, &status));
}

/// Whether an overlaid entity SURVIVES a join's scoped clear.
///
/// Everything but the join's own status entity does. Split out from
/// [`clear_join_overlay`] so the rule can be tested off-wasm: it is the
/// whole contract, and getting it backwards is invisible until a page
/// silently stops rendering.
fn retains_overlay_entity(
    overlaid: &dialog_corpus::Entity,
    status: &dialog_corpus::Entity,
) -> bool {
    overlaid != status
}

/// Run the join operation for `link` from the page at `page`, and drive
/// the overlay-only join status. Always leaves the overlay in a terminal
/// state (status retracted on success, `failed` on error).
///
/// The two differ only when the page carries another host's link
/// (`/join/{link}`): the link is what joins, and the page is where the
/// recipient is, which decides whether success navigates.
async fn run_join(
    env: &crate::router::CommandEnv,
    page: &str,
    link: String,
) -> tonk_schema::invocation::Outcome {
    use std::sync::Arc;
    use tonk_schema::command::{JoinFailure as JoinFailureFact, JoinStatus};
    use tonk_schema::domain::join::{Kind, Reason, Status};
    use tonk_schema::invocation::{Done, Failure};

    let tonk = env.state().read().await.clone();

    // Acquire the profile meta branch — the `/join` view reads
    // `tonk:join/status` from here; overlay writes + their poll target it.
    let session = match tonk
        .reactor
        .profile_repository()
        .branch(&tonk.active_branch)
        .acquire(&tonk.operator)
        .await
    {
        Ok(session) => session,
        Err(e) => {
            log!("join: failed to acquire profile meta branch: {e}");
            return Err(Failure::new("Tonk could not join this space."));
        }
    };

    let status_entity: dialog_corpus::Entity = match JOIN_STATUS_URI.parse() {
        Ok(entity) => entity,
        Err(e) => {
            log!("join: bad status URI: {e}");
            return Err(Failure::new("Tonk could not join this space."));
        }
    };

    // Pending: a fresh attempt clears any prior status, then marks
    // pending. Schedule a poll so the view shows "Joining…".
    clear_join_overlay(&session, &status_entity);
    session.state.assert_overlay(JoinStatus {
        this: status_entity.clone(),
        status: Status(
            "tonk:pending"
                .parse()
                .unwrap_or_else(|_| status_entity.clone()),
        ),
    });
    tonk.reactor.schedule_poll(Arc::clone(&session.state));
    tonk.reactor.run_scheduled_polls(&tonk.operator).await;

    // Use the exact link carried by `<page-mount>`. In particular, do not
    // round-trip the query through `URLSearchParams`: targeted invites may
    // contain empty or repeated fields whose byte-for-byte form matters.
    //
    // The same operation the HTTP join runs, so the content behind the
    // redirect is proven before the redirect fires.
    match join_invite(&tonk, &link).await {
        Ok(outcome) => {
            // Success means the replica is installed, verified, and
            // indexed — its `tonk/space` model is already present, so the
            // redirect cannot land on "Model not found".
            //
            // Clear the in-flight status so the "Joining…" overlay empties,
            // then tell the originating page to redirect into `/space/<subject>`.
            //
            // The redirect is a page capability — the service worker has no
            // `window` — and this command is transient, so it never lands in
            // a branch a subscription could observe. The only channel back to
            // the page that asked is a `postMessage` to its client. We post
            // `{ type: "navigate", href }`; the page's `<tonk-host>` performs
            // the navigation.
            clear_join_overlay(&session, &status_entity);
            tonk.reactor.schedule_poll(Arc::clone(&session.state));
            tonk.reactor.run_scheduled_polls(&tonk.operator).await;
            let href = format!("/space/{key}", key = outcome.key);
            if !outcome.renewed {
                crate::router::navigate::notify_analytics(
                    env.client(),
                    tonk_worker_api::AnalyticsEvent::SpaceJoined {
                        space: outcome.key.clone(),
                    },
                );
            }
            match after_join(page, &href) {
                AfterJoin::Stay => {}
                AfterJoin::ReplaceRoute(route) => {
                    crate::router::navigate::notify_replace_route(env.client(), &route);
                }
                AfterJoin::Navigate(href) => {
                    crate::router::navigate::notify_navigate(env.client(), &href);
                }
            }
            log!(
                "join: succeeded (subject {}, key {})",
                outcome.subject,
                outcome.key
            );
            // The navigation is the page's; whether it lands is not reported.
            Done::with(outcome.subject.this())
        }
        // A visit to a space's address carried no link that could have
        // expired, so it shows no failure: the page it is on already
        // says the space is private and how to get in.
        Err(failure) if is_bare_space_address(page) => {
            clear_join_overlay(&session, &status_entity);
            tonk.reactor.schedule_poll(Arc::clone(&session.state));
            tonk.reactor.run_scheduled_polls(&tonk.operator).await;
            log!("join: the space did not open ({})", failure.kind().as_str());
            // Private is not what is wrong here, and the page cannot tell.
            if failure.kind() == JoinFailureKind::Outdated {
                crate::router::navigate::notify_join_outdated(env.client());
            }
            // The page shows nothing, but the space did not open, so the
            // invocation says so with the same fixed copy.
            Err(Failure::new(failure.kind().message()))
        }
        Err(failure) => {
            // Failure: mark failed + record the fixed copy and its kind,
            // overlay-only. The reason is chosen from the closed set, so
            // neither the URL nor an upstream body can reach the page.
            let kind = failure.kind();
            session.state.assert_overlay(JoinStatus {
                this: status_entity.clone(),
                status: Status(
                    "tonk:failed"
                        .parse()
                        .unwrap_or_else(|_| status_entity.clone()),
                ),
            });
            if kind == JoinFailureKind::Outdated {
                crate::router::navigate::notify_join_outdated(env.client());
            }
            session.state.assert_overlay(JoinFailureFact {
                this: status_entity,
                reason: Reason(kind.message().to_owned()),
                kind: Kind(kind.as_str().to_owned()),
            });
            tonk.reactor.schedule_poll(Arc::clone(&session.state));
            tonk.reactor.run_scheduled_polls(&tonk.operator).await;
            log!("join: failed ({}): {failure:?}", kind.as_str());
            // The fixed copy, never the link or the upstream body.
            Err(Failure::new(kind.message()))
        }
    }
}

/// Post a `{ type: "sync" }` message to the originating client so it
/// dispatches a `tonk:committed` window event, prompting the sync
/// controller to push immediately instead of waiting for the heartbeat.
///
/// Mirrors [`notify_navigate`] exactly — fire-and-forget on a spawned
/// task, no `TonkState` access, so the caller's held read lock is
/// irrelevant.
///
/// [`notify_navigate`]: crate::router::navigate::notify_navigate
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
pub(crate) fn notify_sync(client: Option<&crate::router::ClientId>) {
    use wasm_bindgen::{JsCast, JsValue};
    use wasm_bindgen_futures::{JsFuture, spawn_local};

    let Some(client) = client else {
        log!("notify_sync: no originating client; skipping prompt sync");
        return;
    };
    let client_id = client.0.clone();

    let global: web_sys::ServiceWorkerGlobalScope = match js_sys::global().dyn_into() {
        Ok(g) => g,
        Err(_) => {
            log!("notify_sync: not in a service worker scope; skipping prompt sync");
            return;
        }
    };

    spawn_local(async move {
        let client_value = match JsFuture::from(global.clients().get(&client_id)).await {
            Ok(value) if !value.is_undefined() && !value.is_null() => value,
            Ok(_) => {
                log!("notify_sync: originating client {client_id} is gone; skipping");
                return;
            }
            Err(e) => {
                log!("notify_sync: clients.get failed: {e:?}");
                return;
            }
        };
        let Ok(client) = client_value.dyn_into::<web_sys::Client>() else {
            log!("notify_sync: clients.get did not yield a Client; skipping");
            return;
        };

        let message = js_sys::Object::new();
        let _ = js_sys::Reflect::set(
            &message,
            &JsValue::from_str("type"),
            &JsValue::from_str("sync"),
        );
        if let Err(e) = client.post_message(&message) {
            log!("notify_sync: post_message(sync) failed: {e:?}");
        }
    });
}

/// No page exists on this host to prompt; the background sync loop (or
/// the host's own drain) picks the commit up on its ordinary cadence.
/// Mirrors the native arm of `broadcast` — structural parity so commit
/// sites don't need their own `cfg`s.
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
pub(crate) fn notify_sync(client: Option<&crate::router::ClientId>) {
    let _ = client;
}

/// The inviteless-`/join` guard, pinned on every target: it decides
/// whether the route redeems an invite or returns home.
#[cfg(test)]
mod invite_presence_tests {
    use super::carries_invite;

    #[test]
    fn it_separates_a_redeemable_invite_from_an_empty_visit() {
        assert!(carries_invite(
            "https://tonk.space/join?access=chain&remote=https%3A%2F%2Fs#seed"
        ));
        // A malformed chain is still an ATTEMPT: it must reach the claim
        // path and fail with its reason, not be mistaken for an empty visit.
        assert!(carries_invite("https://tonk.space/join?access=not-a-chain"));

        assert!(!carries_invite("https://tonk.space/join"));
        assert!(!carries_invite("https://tonk.space/join#seed"));
        assert!(
            !carries_invite("https://tonk.space/join?access="),
            "an empty access parameter carries no chain"
        );
        assert!(!carries_invite(
            "https://tonk.space/join?remote=https%3A%2F%2Fs"
        ));
        assert!(!carries_invite("not a url"));
    }

    /// A bare `/join` is the paste page, which stays put; anything under
    /// `/join/` is an attempt to carry a link, even one that is no link.
    #[test]
    fn it_separates_the_paste_page_from_a_carried_link() {
        use super::{carries_link_path, is_paste_page};

        assert!(is_paste_page("https://tonk.space/join"));
        assert!(is_paste_page("https://tonk.space/join/"));
        assert!(is_paste_page("https://tonk.space/join#not-a-link"));
        assert!(!is_paste_page("https://tonk.space/join/x"));
        assert!(!is_paste_page("https://tonk.space/"));

        assert!(carries_link_path(
            "https://tonk.space/join/https://tonk.network/space/did:key:z6Mk#seed"
        ));
        assert!(carries_link_path("https://tonk.space/join/not-a-link"));
        assert!(!carries_link_path("https://tonk.space/join/"));
        assert!(!carries_link_path(
            "https://tonk.space/join?access=abc#seed"
        ));
    }

    /// A ticket link is the space's address with a key seed for its
    /// fragment; the same address without one is the space, which a
    /// visitor stays on rather than being sent home.
    #[test]
    fn it_reads_a_ticket_link_as_an_invite_and_the_bare_space_as_a_visit() {
        use super::{is_bare_space_address, is_space_address};
        let space = "did:key:z6MkhaXgBZDvotDkL5257faiztiGiC2QtKLGpbnnEGta2doK";
        let seed = bs58::encode([6u8; 32]).into_string();

        assert!(carries_invite(&format!(
            "https://tonk.space/space/{space}#{seed}"
        )));
        assert!(!carries_invite(&format!(
            "https://tonk.space/space/{space}"
        )));
        assert!(is_space_address(&format!(
            "https://tonk.space/space/{space}"
        )));
        assert!(!is_space_address("https://tonk.space/join"));

        assert!(is_bare_space_address(&format!(
            "https://tonk.space/space/{space}"
        )));
        assert!(!is_bare_space_address(&format!(
            "https://tonk.space/space/{space}#{seed}"
        )));
        // A link into one of the space's pages is a visit to the space
        // too: the page an absent space renders mounts the join on every
        // route of it, and one that is not opened stays on its wall.
        assert!(is_bare_space_address(&format!(
            "https://tonk.space/space/{space}/inspector"
        )));
        assert!(is_bare_space_address(&format!(
            "https://tonk.space/space/{}/notebook/notebook%3A5d314db6-4bea-4c04-bd8a-0ef2be8a0b5d",
            space.replace(':', "%3A")
        )));
    }

    /// A join from a space's own address, bare or as a ticket link, raw or
    /// percent-encoded, runs on that space's page, so its success leaves
    /// the page where it is; a join from anywhere else navigates to the
    /// space.
    #[test]
    fn it_stays_in_place_after_a_join_from_the_spaces_own_address() {
        use super::opens_in_place;
        let space = "did:key:z6MkhaXgBZDvotDkL5257faiztiGiC2QtKLGpbnnEGta2doK";
        let encoded = space.replace(':', "%3A");
        let seed = bs58::encode([6u8; 32]).into_string();

        for address in [
            format!("https://tonk.space/space/{space}"),
            format!("https://tonk.space/space/{encoded}"),
            format!("https://tonk.space/space/{space}#{seed}"),
            format!("https://tonk.space/space/{encoded}#{seed}"),
            format!("https://tonk.space/space/{space}/inspector"),
            format!("https://tonk.space/space/{encoded}/notebook/notebook%3Ax"),
        ] {
            assert!(opens_in_place(&address), "{address}");
        }
        assert!(!opens_in_place("https://tonk.space/join?access=abc"));
    }

    /// A join that succeeds on a page of the space keeps that page,
    /// whether it installed the space or found it already here: opening
    /// `/space/{did}/seeded` on the device that created the space must
    /// not land on the space's root. A ticket link only drops its seed.
    #[test]
    fn it_keeps_the_route_a_join_ran_on() {
        use super::{AfterJoin, after_join};
        let space = "did:key:z6MkhaXgBZDvotDkL5257faiztiGiC2QtKLGpbnnEGta2doK";
        let encoded = space.replace(':', "%3A");
        let seed = bs58::encode([6u8; 32]).into_string();
        let root = format!("/space/{space}");

        for page in [
            format!("https://tonk.space/space/{space}"),
            format!("https://tonk.space/space/{space}/seeded"),
            format!("https://tonk.space/space/{encoded}/notebook/notebook%3Ax"),
        ] {
            assert_eq!(after_join(&page, &root), AfterJoin::Stay, "{page}");
        }
        assert_eq!(
            after_join(&format!("https://tonk.space/space/{space}#{seed}"), &root),
            AfterJoin::ReplaceRoute(format!("/space/{space}"))
        );
        assert_eq!(
            after_join(
                &format!("https://tonk.space/space/{encoded}/notebook/notebook%3Ax#{seed}"),
                &root
            ),
            AfterJoin::ReplaceRoute(format!("/space/{encoded}/notebook/notebook%3Ax"))
        );
        assert_eq!(
            after_join("https://tonk.space/join?access=abc", &root),
            AfterJoin::Navigate(root.clone())
        );
    }
}

/// The join's overlay clear must be SCOPED. The branch overlay is
/// shared: the tab's `:tonk/site` facts (path, route, concept) live
/// there too, and every view on the page resolves through them. A
/// blanket clear wiped the site out from under the page on each
/// `/join` mount, so the site display lost its entity and fell back to
/// its spinner forever. Pinned here because the failure is silent —
/// nothing errors, the page just stops rendering.
#[cfg(test)]
mod overlay_scope_tests {
    use super::{JOIN_STATUS_URI, retains_overlay_entity};
    use dialog_corpus::Entity;

    #[test]
    fn it_clears_only_the_joins_own_overlay_entity() {
        let status: Entity = JOIN_STATUS_URI.parse().expect("status URI parses");

        assert!(
            !retains_overlay_entity(&status, &status),
            "the join's own status is what the clear is for"
        );

        for foreign in ["tonk:site", "tonk:join/route", "tonk:replica"] {
            assert!(
                retains_overlay_entity(&foreign.parse::<Entity>().expect("URI parses"), &status),
                "{foreign} belongs to the page, not to this join"
            );
        }
    }
}

/// Native end-to-end coverage for the invite's advisory `name`: a fresh
/// join seeds the account directory's [`tonk_schema::SpaceName`] from the
/// link, a renewal never overwrites what the directory already carries,
/// and a later authoritative record supersedes the seeded value — the
/// full "labeled immediately, stale at worst, catches up" contract.
#[cfg(all(test, not(all(target_arch = "wasm32", target_os = "unknown"))))]
mod invite_name_tests {
    use super::*;
    use dialog_credentials::ed25519::Ed25519Signer;
    use dialog_query::{Query, Term};
    use dialog_ucan_core::subject::Subject as UcanSubject;
    use dialog_ucan_core::{DelegationBuilder, DelegationChain};
    use dialog_varsig::Principal as _;
    use tonk_invite::{Invite, InviteAudience};

    /// Hand-craft an audience-open, remote-free invite URL carrying a
    /// display name. Distinct tag bytes give distinct subjects and
    /// ephemerals, so tests never collide on a routing key.
    async fn named_invite_url(subject_tag: u8, ephemeral_tag: u8, name: &str) -> (String, String) {
        let subject_signer = Ed25519Signer::import(&[subject_tag; 32]).await.unwrap();
        let subject = subject_signer.did();
        let key = subject.repo_key().to_owned();
        let ephemeral = Ed25519Signer::import(&[ephemeral_tag; 32]).await.unwrap();
        let delegation = DelegationBuilder::new()
            .issuer(dialog_credentials::Signer::from(subject_signer))
            .audience(&ephemeral.did())
            .subject(UcanSubject::Specific(subject.clone()))
            .command(vec![])
            .try_build()
            .await
            .unwrap();
        let invite = Invite::new(
            DelegationChain::new(delegation),
            InviteAudience::Open {
                seed: [ephemeral_tag; 32],
            },
            None,
        )
        .await
        .unwrap()
        .with_space_name(Some(name.to_owned()));
        (invite.to_url("https://tonk.network/join").unwrap(), key)
    }

    /// The directory's name rows for `key`, read off the profile branch
    /// the way the Hub reads them.
    async fn directory_name(state: &crate::router::AppState, key: &str) -> Vec<String> {
        let subject: dialog_varsig::Did = key.parse().expect("subject parses");
        let tonk = state.read().await;
        let profile = tonk
            .reactor
            .profile_repository()
            .branch(&tonk.active_branch)
            .acquire(&tonk.operator)
            .await
            .expect("profile branch opens");
        let rows: Vec<tonk_schema::SpaceName> = profile
            .handle()
            .query()
            .select(Query::<tonk_schema::SpaceName> {
                this: Term::from(subject.this()),
                name: Term::var("name"),
            })
            .perform(&tonk.operator)
            .try_vec()
            .await
            .expect("space-name query");
        rows.into_iter().map(|row| row.name.0).collect()
    }

    #[dialog_common::test]
    async fn local_space_link_rejects_another_subject_before_joining() {
        let state = crate::router::command::tests::native::test_state().await;
        let (invite, key) = named_invite_url(60, 61, "Unapproved space").await;
        let subject: Did = key.parse().unwrap();
        let approved = Ed25519Signer::generate().await.unwrap().did();
        let tonk = state.read().await;
        let result = join_for_local_space_link(&tonk, &invite, &approved).await;
        assert!(matches!(result, Err(TonkWorkerError::Forbidden(_))));
        assert!(!find_replica_for_subject(&tonk, &subject).await.unwrap());
        assert!(
            tonk.profile
                .access()
                .prove(
                    dialog_capability::Subject::from(subject.clone())
                        .attenuate(dialog_effects::Use)
                )
                .audience(&tonk.operator)
                .perform(&tonk.operator)
                .await
                .is_err()
        );
        join_for_local_space_link(&tonk, &invite, &subject)
            .await
            .expect("the approved invitation still joins normally");
        assert!(find_replica_for_subject(&tonk, &subject).await.unwrap());
        drop(tonk);
        assert_eq!(directory_name(&state, &key).await, vec!["Unapproved space"]);
    }

    #[dialog_common::test]
    async fn it_seeds_the_directory_name_from_the_invite_and_lets_the_record_catch_up() {
        let state = crate::router::command::tests::native::test_state().await;
        let (url, key) = named_invite_url(0xA1, 0xA2, "Garden Plans").await;

        // Fresh join: the space is labeled the moment it appears, from
        // the (possibly stale) mint-time name — not nameless until sync.
        {
            let tonk = state.read().await;
            join_invite(&tonk, &url).await.expect("the join succeeds");
        }
        assert_eq!(
            directory_name(&state, &key).await,
            vec!["Garden Plans".to_string()],
            "a fresh join seeds the directory name from the invite"
        );

        // Renewal with a fresher link: the directory keeps what it has.
        // The second link's name is DIFFERENT precisely to prove the
        // renewal path never writes it — by the time a replica exists,
        // the local record is at least as fresh as any link.
        let (renewal, renewal_key) = named_invite_url(0xA1, 0xA3, "Stale Old Label").await;
        assert_eq!(key, renewal_key, "same subject, same routing key");
        {
            let tonk = state.read().await;
            join_invite(&tonk, &renewal)
                .await
                .expect("the renewal succeeds");
        }
        assert_eq!(
            directory_name(&state, &key).await,
            vec!["Garden Plans".to_string()],
            "a renewed join must not overwrite the directory name"
        );

        // Catch-up: the authoritative record path (what the account
        // reconcile and the rename provider both write through) is
        // cardinality-one on the directory entity, so the seeded value
        // is superseded in place, never accumulated beside.
        {
            let tonk = state.read().await;
            let subject: dialog_varsig::Did = key.parse().unwrap();
            let configuration = invite_configuration(&subject, None, None).unwrap();
            super::super::repository::record_space_mount(
                &tonk,
                &subject,
                &configuration,
                Some("Hydrated Real Name"),
            )
            .await;
        }
        assert_eq!(
            directory_name(&state, &key).await,
            vec!["Hydrated Real Name".to_string()],
            "the authoritative record supersedes the invite-seeded name"
        );
    }

    /// A PASTED short link, end to end through the command provider: the
    /// deep-link flow lets the browser follow the 301, but a paste hands
    /// the worker the `/@/{hash}#seed` form verbatim — without
    /// resolution it carries no `access=` and would silently read as a
    /// bare visit. The one-shot server is the shortcut host answering
    /// the redirect; the fragment (the seed) rides the pasted string,
    /// never the wire.
    #[dialog_common::test]
    async fn it_resolves_a_pasted_short_link_before_joining() {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

        let state = crate::router::command::tests::native::test_state().await;
        let (long, key) = named_invite_url(0xC1, 0xC2, "Shortcut Space").await;
        let (target, fragment) = long
            .split_once('#')
            .expect("an open invite carries a seed fragment");
        let target = target.to_owned();

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("the shortcut host binds");
        let port = listener
            .local_addr()
            .expect("the bound address reads")
            .port();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.expect("the probe connects");
            let mut request = [0u8; 1024];
            let _ = socket.read(&mut request).await;
            let response = format!(
                "HTTP/1.1 301 Moved Permanently\r\nLocation: {target}\r\nContent-Length: 0\r\n\r\n"
            );
            socket
                .write_all(response.as_bytes())
                .await
                .expect("the redirect writes");
        });
        let short = format!(
            "http://127.0.0.1:{port}/@/2eyEBFxYVkAy4zRTAtpJEeXAWyzScUYDkxhaizAgZgcF#{fragment}"
        );

        // The same transient the Hub paste form commits, through the
        // full dispatch path (profile origin selects the vocabulary
        // that carries Join).
        let record = serde_json::json!({ "url": short });
        let changes = crate::router::command::tests::sends(":tonk/join", record);
        crate::router::command::invoke_commands(
            &state,
            crate::router::command::CommandOrigin::default(),
            changes,
        )
        .await;
        server.await.expect("the shortcut host served");

        assert_eq!(
            directory_name(&state, &key).await,
            vec!["Shortcut Space".to_string()],
            "a pasted short link resolves to the long form and joins, \
             seeding the invite's signed name"
        );
    }

    /// An invite carried to this host's `/join` (`/join/{link}`) is
    /// joined through the page's own command, not sent home as a bare
    /// `/join` visit.
    #[dialog_common::test]
    async fn it_joins_a_link_carried_to_join() {
        let state = crate::router::command::tests::native::test_state().await;
        let (link, key) = named_invite_url(0xD1, 0xD2, "Carried Space").await;
        let page = tonk_invite::join_address::carrying(
            &url::Url::parse("https://tonk.foundation/").unwrap(),
            &link,
        )
        .unwrap();

        let record = serde_json::json!({ "url": page });
        let changes = crate::router::command::tests::sends(":tonk/join", record);
        crate::router::command::invoke_commands(
            &state,
            crate::router::command::CommandOrigin::default(),
            changes,
        )
        .await;

        assert_eq!(
            directory_name(&state, &key).await,
            vec!["Carried Space".to_string()],
            "the carried invite joins as the invite it is"
        );
    }

    /// A ticket link minted on the host serving a space, carried to
    /// another host's `/join`, is claimed from the host that minted it,
    /// and the space lands in the recipient's profile with that host as
    /// its remote. The recipient holds no account at the serving host.
    #[dialog_common::test]
    async fn it_joins_another_hosts_ticket_link_carried_to_join() {
        use axum::extract::{Extension, Path, State};

        let (owner, _service, _root, remote) =
            crate::router::account_state::tests::ready_account_state(None).await;
        let owner: crate::router::AppState = std::sync::Arc::new(crate::StateLock::new(owner));
        let key = super::super::repository::create_space_inner(&owner, "Elsewhere", None)
            .await
            .expect("the space creates");
        super::super::repository::enable_sync_inner(&owner, &key, &remote)
            .await
            .expect("the remote attaches");
        let subject: Did = key.parse().expect("the key is the space's DID");

        let serving = url::Url::parse(&remote).expect("the fixture remote is a URL");
        let Json(minted) = super::super::create_invite::create_invite(
            State(owner.clone()),
            Path(key.clone()),
            Extension(crate::axum::RequestOrigin::parse(serving.as_str()).unwrap()),
            axum::body::Bytes::new(),
        )
        .await
        .expect("the owner mints an open invite");
        let tonk_worker_api::CreateInviteResponse::Open { url: link, .. } = minted else {
            panic!("an invite with no recipient is open");
        };
        assert!(
            matches!(Ticket::parse_url(link.as_str()), Ok(Some(_))),
            "the serving host keeps the grant as a ticket"
        );

        // The recipient pulls what the owner pushed, as the host's sync
        // loop would have published it.
        {
            let tonk = owner.read().await;
            tonk.reactor
                .repository(&key)
                .branch(DEFAULT_BRANCH)
                .acquire(&tonk.operator)
                .await
                .expect("content branch opens")
                .handle()
                .push()
                .perform(&tonk.operator)
                .await
                .expect("content reaches the service");
        }

        let elsewhere = url::Url::parse("https://tonk.foundation/").unwrap();
        let address = tonk_invite::join_address::carrying(&elsewhere, link.as_str())
            .expect("the link is carried");
        let recipient = crate::router::command::tests::native::test_state().await;
        let recipient = recipient.read().await;
        let joined = join_invite(&recipient, &address)
            .await
            .expect("the carried ticket link joins");
        assert_eq!(joined.subject, subject);
        assert!(!joined.renewed, "the first join installs a replica");
        assert!(
            find_replica_for_subject(&recipient, &subject)
                .await
                .expect("replica lookup"),
            "the space is in the recipient's profile"
        );

        let repository = recipient
            .profile
            .space(key.as_str())
            .load()
            .perform(&recipient.operator)
            .await
            .expect("the joined replica loads");
        let info = build_repository_info(&recipient, &key, &repository).await;
        let address = info
            .remote
            .get(DEFAULT_REMOTE)
            .map(|configured| serde_json::to_string(&configured.address).unwrap())
            .expect("the joined space has a remote");
        let host = serving.host_str().unwrap();
        assert!(
            address.contains(&format!("{host}:{}", serving.port().unwrap())),
            "the remote is the host that minted the link: {address}"
        );
        assert!(
            !address.contains("tonk.foundation"),
            "not the host it was carried to: {address}"
        );
    }

    #[dialog_common::test]
    async fn it_joins_a_nameless_invite_without_inventing_a_name() {
        let state = crate::router::command::tests::native::test_state().await;
        let subject_signer = Ed25519Signer::import(&[0xB1; 32]).await.unwrap();
        let subject = subject_signer.did();
        let key = subject.repo_key().to_owned();
        let ephemeral = Ed25519Signer::import(&[0xB2; 32]).await.unwrap();
        let delegation = DelegationBuilder::new()
            .issuer(dialog_credentials::Signer::from(subject_signer))
            .audience(&ephemeral.did())
            .subject(UcanSubject::Specific(subject.clone()))
            .command(vec![])
            .try_build()
            .await
            .unwrap();
        let invite = Invite::new(
            DelegationChain::new(delegation),
            InviteAudience::Open { seed: [0xB2; 32] },
            None,
        )
        .await
        .unwrap();
        let url = invite.to_url("https://tonk.network/join").unwrap();

        {
            let tonk = state.read().await;
            join_invite(&tonk, &url).await.expect("the join succeeds");
        }
        assert_eq!(
            directory_name(&state, &key).await,
            Vec::<String>::new(),
            "a link minted before the name rode the URL seeds nothing"
        );
    }
}

#[cfg(all(test, target_arch = "wasm32", target_os = "unknown"))]
pub(crate) mod tests {
    use super::{DEFAULT_BRANCH, membership_has_name};
    use wasm_bindgen_test::wasm_bindgen_test_configure;
    wasm_bindgen_test_configure!(run_in_service_worker);

    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use tower::ServiceExt;

    use dialog_credentials::ed25519::Ed25519Signer;
    use dialog_ucan_core::subject::Subject as UcanSubject;
    use dialog_ucan_core::{DelegationBuilder, DelegationChain};
    use dialog_varsig::Principal as _;
    use tonk_invite::{Invite, InviteAudience};
    use tonk_schema::prelude::DidExt as _;
    use tonk_schema::{Invitation, MemberName, MemberRole, Membership};

    use crate::router::api_router_with_state;
    use crate::router::repository::build_repository_info;
    use crate::router::tests::{
        attach_remote, content_invitations, content_invited_via, content_member_roles,
        content_memberships, put_repo, test_state, test_state_without_root,
    };

    /// Hand-craft an audience-open invite URL for a synthetic
    /// repository subject. Distinct tag bytes give distinct
    /// subjects/ephemerals. Returns the URL plus the subject's routing
    /// key (the repo the join mounts the claimer's replica under).
    pub(crate) async fn handcrafted_invite_url(
        subject_tag: u8,
        ephemeral_tag: u8,
    ) -> (String, String) {
        crate::router::tests::open_invite_url(subject_tag, ephemeral_tag, None).await
    }

    /// The same open invite, but advertising an access service. The host
    /// does not exist, so any staged pull against it fails the way a
    /// remote outage does.
    async fn unreachable_invite_url(subject_tag: u8, ephemeral_tag: u8) -> (String, String) {
        crate::router::tests::open_invite_url(
            subject_tag,
            ephemeral_tag,
            Some("https://sync.invalid.test/ucan/"),
        )
        .await
    }

    /// Hand-craft an audience-scoped invite: only `audience` can redeem
    /// it, and no fragment carries a redelegation seed.
    async fn targeted_invite_url(
        subject_tag: u8,
        audience: &dialog_varsig::Did,
    ) -> (String, String) {
        let subject_signer = Ed25519Signer::import(&[subject_tag; 32]).await.unwrap();
        let subject = subject_signer.did();
        let key = subject.repo_key().to_owned();
        let delegation = DelegationBuilder::new()
            .issuer(dialog_credentials::Signer::from(subject_signer))
            .audience(audience)
            .subject(UcanSubject::Specific(subject.clone()))
            .command(vec![])
            .try_build()
            .await
            .unwrap();
        let invite = Invite::new(
            DelegationChain::new(delegation),
            InviteAudience::Scoped,
            None,
        )
        .await
        .unwrap();
        (invite.to_url("https://tonk.network/join").unwrap(), key)
    }

    /// Everything a failed join must leave untouched, in one value.
    ///
    /// Covers the profile index and its seeding status, the shared
    /// roster on the subject's content branch, and whether the accepted
    /// authority proves — i.e. every surface the recipient can observe
    /// after an attempt.
    #[derive(Debug, Clone, PartialEq, Eq)]
    struct JoinSnapshot {
        /// Routing keys of every replica the profile indexes.
        replicas: Vec<String>,
        /// Seeding status of each indexed replica, key-sorted.
        statuses: Vec<(String, String)>,
        /// Membership entities on the subject's content branch.
        members: Vec<String>,
        /// Role stamps on the subject's content branch.
        roles: Vec<String>,
        /// Provenance stamps on the subject's content branch.
        provenance: Vec<String>,
        /// Whether durable proof storage authorizes the worker for the subject.
        authority: bool,
    }

    async fn snapshot(state: &crate::router::AppState, key: &str) -> JoinSnapshot {
        use dialog_query::{Output as _, Query, Term};

        // The routing key *is* the subject DID; there is no suffix to strip.
        let subject: dialog_varsig::Did = key.parse().expect("subject parses");

        let (replicas, statuses, authority) = {
            let tonk = state.read().await;
            let profile = tonk
                .reactor
                .profile_repository()
                .branch(&tonk.active_branch)
                .acquire(&tonk.operator)
                .await
                .expect("profile meta opens");
            let rows: Vec<tonk_schema::Replica> = profile
                .handle()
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
                .expect("replica query");
            let stamps: Vec<tonk_schema::SpaceStatus> = profile
                .handle()
                .query()
                .select(Query::<tonk_schema::SpaceStatus> {
                    this: Term::var("this"),
                    status: Term::var("status"),
                })
                .perform(&tonk.operator)
                .try_vec()
                .await
                .expect("status query");
            let mut replicas: Vec<String> =
                rows.iter().map(|row| row.subject.0.to_string()).collect();
            replicas.sort();
            let mut statuses: Vec<(String, String)> = stamps
                .iter()
                .map(|stamp| (stamp.this.to_string(), stamp.status.0.to_string()))
                .collect();
            statuses.sort();
            let authority = tonk
                .profile
                .access()
                .prove(
                    dialog_capability::Subject::from(subject.clone())
                        .attenuate(dialog_effects::Use),
                )
                .audience(&tonk.operator)
                .perform(&tonk.operator)
                .await
                .is_ok();
            (replicas, statuses, authority)
        };

        // A repository the profile does not index may still exist in
        // storage from a resumable attempt; read it when it loads, and
        // treat an absent one as empty rather than a failure.
        let (members, roles, provenance) = if replicas.iter().any(|entry| entry == key) {
            let mut members: Vec<String> = content_memberships(state, key)
                .await
                .iter()
                .map(|row| row.this().to_string())
                .collect();
            members.sort();
            let mut roles: Vec<String> = content_member_roles(state, key)
                .await
                .iter()
                .map(|row| format!("{}={}", row.this, row.role.0))
                .collect();
            roles.sort();
            let mut provenance: Vec<String> = content_invited_via(state, key)
                .await
                .iter()
                .map(|row| format!("{}={}", row.this, row.invitation.0))
                .collect();
            provenance.sort();
            (members, roles, provenance)
        } else {
            (Vec::new(), Vec::new(), Vec::new())
        };

        JoinSnapshot {
            replicas,
            statuses,
            members,
            roles,
            provenance,
            authority,
        }
    }

    pub(crate) async fn post_join(app: &axum::Router, url: &str) -> StatusCode {
        post_invite(app, "/api/profile/join", url).await
    }

    async fn post_invite(app: &axum::Router, path: &str, url: &str) -> StatusCode {
        let body = serde_json::json!({ "url": url }).to_string();
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(path)
                    .method("POST")
                    .header("content-type", "application/json")
                    .body(Body::from(body))
                    .unwrap(),
            )
            .await
            .unwrap();
        response.status()
    }

    /// The entity a roster row is keyed on: the account root, not the
    /// device. Every roster write resolves the member through
    /// `account::member_did`, so a test that looked up its own row by
    /// profile DID would never find it.
    async fn member_entity(state: &crate::router::AppState) -> dialog_corpus::Entity {
        let tonk = state.read().await;
        crate::router::identity::root_did(&tonk)
            .await
            .expect("the test profile has a local root")
            .this()
    }

    #[dialog_common::test]
    async fn durable_join_persists_and_builds_a_named_root_ending_backup() {
        use tonk_account::prefix::SPACE_ROOT_SITE_PREFIX;
        use tonk_schema::RepositoryName;
        use tonk_schema::prelude::DidExt as _;

        let (app, state, _lsp) = api_router_with_state(test_state().await);
        let (url, key) = handcrafted_invite_url(105, 106).await;
        assert_eq!(post_join(&app, &url).await, StatusCode::CREATED);
        let subject: dialog_varsig::Did = key.parse().unwrap();
        let remote = crate::router::repository::RepositoryConfiguration::default()
            .remote(
                "origin",
                crate::router::repository::RemoteConfiguration::new(
                    dialog_repository::SiteAddress::from(dialog_remote_ucan::UcanAddress::new(
                        "https://sync.example.test/ucan/",
                    )),
                )
                .subject(subject.clone())
                .revocation_url("https://relay.example.test/revocations/".parse().unwrap()),
            )
            .branch(
                "main",
                crate::router::repository::BranchConfiguration::default()
                    .upstream("origin", "main"),
            );
        let attached = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(format!("/api/repository/{key}/remote"))
                    .method("POST")
                    .header("content-type", "application/json")
                    .body(Body::from(serde_json::to_vec(&remote).unwrap()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(attached.status(), StatusCode::OK);
        {
            let tonk = state.read().await;
            tonk.reactor
                .repository(&key)
                .branch("main")
                .transaction()
                .assert(RepositoryName {
                    this: subject.this(),
                    name: tonk_schema::domain::repo::Name("joined-garden".to_string()),
                })
                .commit()
                .perform(&tonk.operator)
                .await
                .unwrap();
        }
        let (root, persisted) = {
            let tonk = state.read().await;
            let root = crate::router::identity::root_did(&tonk).await.unwrap();
            let bytes = tonk
                .profile
                .secrets()
                .site(format!("{SPACE_ROOT_SITE_PREFIX}{subject}"))
                .load::<Vec<u8>>()
                .perform(&tonk.profile)
                .await
                .unwrap();
            (root, bytes)
        };
        let chain = dialog_ucan_core::DelegationChain::try_from(persisted.as_slice())
            .expect("the persisted space-root prefix parses");
        assert_eq!(chain.audience(), &root, "the prefix ends at the root");
    }

    /// Joining an invite records the claimer's membership, the
    /// invitation (self-healed — the minter never wrote one), and the
    /// provenance stamp linking them.
    #[dialog_common::test]
    async fn it_records_membership_and_provenance_on_join() {
        let (app, state, _lsp) = api_router_with_state(test_state().await);
        let (url, key) = handcrafted_invite_url(10, 11).await;
        let expected = {
            let parsed = Invite::parse_url(&url).await.unwrap();
            Invitation::from_chain(&parsed.chain).unwrap()
        };

        assert_eq!(post_join(&app, &url).await, StatusCode::CREATED);

        let memberships = content_memberships(&state, &key).await;
        let member_entity = member_entity(&state).await;
        assert!(memberships.iter().any(|m| m.member.0 == member_entity));

        let invitations = content_invitations(&state, &key).await;
        assert!(
            invitations.iter().any(|i| i.this == expected.this),
            "invitation self-healed from the URL",
        );

        let stamps = content_invited_via(&state, &key).await;
        let membership_entity = memberships
            .iter()
            .find(|m| m.member.0 == member_entity)
            .unwrap()
            .this()
            .clone();
        let stamp = stamps
            .iter()
            .find(|s| s.this == membership_entity)
            .expect("provenance stamp present");
        assert_eq!(stamp.invitation.0, expected.this);

        // This fixture grants the space root command, which admits an admin.
        let roles = content_member_roles(&state, &key).await;
        let role = roles
            .iter()
            .find(|r| r.this == membership_entity)
            .expect("role stamped on the claimer's membership");
        assert_eq!(role.role.0.to_string(), MemberRole::ADMIN);
    }

    /// Claiming an invite names the claimer on the repo meta.
    #[dialog_common::test]
    async fn it_records_the_claimer_name_on_join() {
        let (app, state, _lsp) = api_router_with_state(test_state().await);
        let (url, key) = handcrafted_invite_url(30, 31).await;

        assert_eq!(post_join(&app, &url).await, StatusCode::CREATED);

        let memberships = content_memberships(&state, &key).await;
        let names = crate::router::tests::content_member_names(&state, &key).await;
        let member_entity = member_entity(&state).await;
        let membership_entity = memberships
            .iter()
            .find(|m| m.member.0 == member_entity)
            .expect("claimer membership present")
            .this()
            .clone();
        assert_eq!(names.len(), 1, "one name row per membership entity");
        assert!(
            names
                .iter()
                .any(|n| n.this == membership_entity && !n.name.0.is_empty()),
            "the claimer is named on their membership",
        );
    }

    /// A claimer's member entry records the inviter via provenance.
    #[dialog_common::test]
    async fn it_reports_provenance_in_members() {
        let (app, state, _lsp) = api_router_with_state(test_state().await);
        let (url, key) = handcrafted_invite_url(40, 41).await;
        let expected = {
            let parsed = Invite::parse_url(&url).await.unwrap();
            Invitation::from_chain(&parsed.chain).unwrap()
        };

        assert_eq!(post_join(&app, &url).await, StatusCode::CREATED);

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
            build_repository_info(&tonk, &key, &repository).await
        };

        let me = info
            .members
            .iter()
            .find(|m| m.is_self)
            .expect("self present");
        assert_eq!(
            me.invited_by.as_deref(),
            Some(expected.inviter.0.to_string().as_str()),
            "claimer records the invitation's inviter as provenance",
        );
    }

    /// A second claim against the same subject (Renewed) preserves a
    /// name already chosen for the membership instead of replacing it
    /// with the joining device's local display name.
    #[dialog_common::test]
    async fn it_does_not_overwrite_an_existing_name_on_a_renewed_join() {
        let (app, state, _lsp) = api_router_with_state(test_state().await);
        let (url_a, key) = handcrafted_invite_url(60, 61).await;
        let (url_b, _) = handcrafted_invite_url(60, 62).await;

        assert_eq!(post_join(&app, &url_a).await, StatusCode::CREATED);

        let member_entity = member_entity(&state).await;
        let membership_entity = content_memberships(&state, &key)
            .await
            .into_iter()
            .find(|m| m.member.0 == member_entity)
            .expect("claimer membership present")
            .this()
            .clone();
        {
            let tonk = state.read().await;
            tonk.reactor
                .repository(&key)
                .branch(DEFAULT_BRANCH)
                .transaction()
                .assert(MemberName::new(
                    membership_entity.clone(),
                    "Chosen Name".to_string(),
                ))
                .commit()
                .perform(&tonk.operator)
                .await
                .expect("existing name commits");
        }

        assert_eq!(post_join(&app, &url_b).await, StatusCode::OK);

        let names = crate::router::tests::content_member_names(&state, &key).await;
        assert_eq!(
            names
                .iter()
                .find(|name| name.this == membership_entity)
                .map(|name| name.name.0.as_str()),
            Some("Chosen Name"),
            "renewed join preserves the existing member name",
        );
    }

    /// The name guard is a local read followed by a local write, not a
    /// linearizable first-writer lock: two replicas reading the same empty
    /// base both decide that they may stamp a name.
    #[dialog_common::test]
    async fn it_allows_concurrent_snapshots_to_both_choose_to_name_a_membership() {
        let member = Ed25519Signer::import(&[63u8; 32]).await.unwrap().did();
        let repository = Ed25519Signer::import(&[64u8; 32]).await.unwrap().did();
        let membership = Membership::new(member, repository);
        let empty_base: Vec<MemberName> = Vec::new();

        let first_replica_should_name = !membership_has_name(&empty_base, &membership);
        let second_replica_should_name = !membership_has_name(&empty_base, &membership);

        assert!(first_replica_should_name);
        assert!(second_replica_should_name);
    }

    /// A second claim against the same subject (Renewed) records the
    /// new invitation but leaves the original provenance stamp alone.
    #[dialog_common::test]
    async fn it_does_not_overwrite_provenance_on_a_renewed_join() {
        let (app, state, _lsp) = api_router_with_state(test_state().await);
        // Same subject signer (tag 20), two different ephemerals.
        let (url_a, key) = handcrafted_invite_url(20, 21).await;
        let (url_b, _) = handcrafted_invite_url(20, 22).await;
        let expected_a = {
            let parsed = Invite::parse_url(&url_a).await.unwrap();
            Invitation::from_chain(&parsed.chain).unwrap()
        };
        let expected_b = {
            let parsed = Invite::parse_url(&url_b).await.unwrap();
            Invitation::from_chain(&parsed.chain).unwrap()
        };

        assert_eq!(post_join(&app, &url_a).await, StatusCode::CREATED);
        assert_eq!(post_join(&app, &url_b).await, StatusCode::OK);

        // The Renewed path still records the second invitation, even
        // though it leaves provenance pinned to the first.
        let invitations = content_invitations(&state, &key).await;
        assert!(
            invitations.iter().any(|i| i.this == expected_a.this),
            "first invitation recorded",
        );
        assert!(
            invitations.iter().any(|i| i.this == expected_b.this),
            "renewed join records the second invitation too",
        );

        let stamps = content_invited_via(&state, &key).await;
        // Exactly one stamp for this membership, still pointing at the
        // first invitation.
        let memberships = content_memberships(&state, &key).await;
        let member_entity = member_entity(&state).await;
        let membership_entity = memberships
            .iter()
            .find(|m| m.member.0 == member_entity)
            .unwrap()
            .this()
            .clone();
        let mine: Vec<_> = stamps
            .iter()
            .filter(|s| s.this == membership_entity)
            .collect();
        assert_eq!(mine.len(), 1, "exactly one provenance stamp");
        assert_eq!(mine[0].invitation.0, expected_a.this, "first invite wins");
    }

    /// A member claiming an invite they minted themselves gets no
    /// provenance stamp — self-invites are not provenance.
    #[dialog_common::test]
    async fn it_skips_provenance_for_self_claims() {
        let (app, state, _lsp) = api_router_with_state(test_state().await);

        // Create own repo (addressed by its routing key), mint own invite.
        // The mint route refuses a local-only repo, so attach a remote first.
        let key = put_repo(&app, "test-self-claim").await;
        attach_remote(&app, &key, "https://sync.example.test/ucan/").await;
        // The mint route derives its link base from the request origin,
        // which the browser conversion boundary attaches. A request built
        // here bypasses that boundary, so supply it directly.
        let minted_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(format!("/api/repository/{key}/invite"))
                    .method("POST")
                    .header("content-type", "application/json")
                    .extension(crate::axum::RequestOrigin::parse("https://tonk.network/").unwrap())
                    .body(Body::from("{}"))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(minted_resp.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(minted_resp.into_body(), usize::MAX)
            .await
            .unwrap();
        let minted: crate::router::CreateInviteResponse = serde_json::from_slice(&bytes).unwrap();

        // Claiming own invite hits the Renewed path.
        assert_eq!(post_join(&app, minted.url().as_str()).await, StatusCode::OK);

        // The claimer's own membership exists, but no stamp on it.
        let memberships = content_memberships(&state, &key).await;
        let member_entity = member_entity(&state).await;
        let membership_entity = memberships
            .iter()
            .find(|m| m.member.0 == member_entity)
            .expect("founder membership present")
            .this()
            .clone();
        let stamps = content_invited_via(&state, &key).await;
        assert!(
            !stamps.iter().any(|s| s.this == membership_entity),
            "self-claims must not stamp provenance",
        );

        // The creator is the founder, and reclaiming their own invite must
        // NOT demote them to member (role is first-wins).
        let roles = content_member_roles(&state, &key).await;
        let role = roles
            .iter()
            .find(|r| r.this == membership_entity)
            .expect("founder role stamped at creation");
        assert_eq!(role.role.0.to_string(), MemberRole::FOUNDER);
    }

    /// An account-holder's claim keys the roster row on their root DID,
    /// and no device-keyed row is written.
    #[dialog_common::test]
    async fn it_keys_membership_on_the_root_did_for_an_account_holder() {
        let (app, state, _lsp) = api_router_with_state(test_state().await);

        let (root_did, device_did) = {
            let state = state.read().await;
            (
                crate::router::identity::root_did(&state).await.unwrap(),
                state.profile.did(),
            )
        };

        // Join an invite.
        let (url, key) = handcrafted_invite_url(50, 51).await;
        assert_eq!(post_join(&app, &url).await, StatusCode::CREATED);

        let memberships = content_memberships(&state, &key).await;
        let root_entity = root_did.this();
        let device_entity = device_did.this();
        assert!(
            memberships.iter().any(|m| m.member.0 == root_entity),
            "membership keyed on the root did",
        );
        assert!(
            !memberships.iter().any(|m| m.member.0 == device_entity),
            "no device-keyed row was written",
        );

        // The viewer's self row must resolve against the same root DID
        // the membership is keyed on, not the device DID — otherwise an
        // account-linked user never matches their own roster row.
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
            build_repository_info(&tonk, &key, &repository).await
        };
        let me = info
            .members
            .iter()
            .find(|m| m.is_self)
            .expect("self present");
        assert_eq!(
            me.did,
            root_did.to_string(),
            "self row resolves against the account root, not the device did",
        );
    }

    #[dialog_common::test]
    async fn local_space_link_rejects_another_subject_before_joining() {
        let (_, state, _lsp) = api_router_with_state(test_state().await);
        let (invite, key) = handcrafted_invite_url(60, 61).await;
        let approved = Ed25519Signer::generate().await.unwrap().did();
        let before = snapshot(&state, &key).await;
        let result =
            super::join_for_local_space_link(&*state.read().await, &invite, &approved).await;
        assert!(matches!(result, Err(crate::TonkWorkerError::Forbidden(_))));
        assert_eq!(snapshot(&state, &key).await, before);

        let subject = key.parse().unwrap();
        super::join_for_local_space_link(&*state.read().await, &invite, &subject)
            .await
            .expect("the approved invitation still joins normally");
        assert_ne!(snapshot(&state, &key).await, before);
    }

    // ----- a failed join leaves nothing behind -----

    #[dialog_common::test]
    async fn it_leaves_no_trace_when_the_url_is_not_an_invite() {
        let (app, state, _lsp) = api_router_with_state(test_state().await);
        let (_, key) = handcrafted_invite_url(60, 61).await;
        let before = snapshot(&state, &key).await;

        assert_eq!(
            post_join(&app, "https://tonk.network/join?access=not-base58").await,
            StatusCode::BAD_REQUEST,
        );

        assert_eq!(snapshot(&state, &key).await, before);
    }

    #[dialog_common::test]
    async fn it_leaves_no_trace_when_the_invite_names_another_identity() {
        let (app, state, _lsp) = api_router_with_state(test_state().await);
        let stranger = Ed25519Signer::import(&[99u8; 32]).await.unwrap();
        let (url, key) = targeted_invite_url(62, &stranger.did()).await;
        let before = snapshot(&state, &key).await;

        assert_eq!(post_join(&app, &url).await, StatusCode::FORBIDDEN);

        assert_eq!(
            snapshot(&state, &key).await,
            before,
            "a wrong-recipient join records nothing",
        );
    }

    /// The invite parses and the audience matches; only the remote is
    /// gone. Nothing the user can see may be recorded — the replica never
    /// enters the profile index and the roster stays empty. The candidate
    /// chain, saved before the pull that exercises it, is the one
    /// deliberate residue: unused authority is inert (the remote is the
    /// enforcement point) and delegation pruning reclaims it, which is
    /// what lets the join run as plain dialog instead of through a
    /// side store.
    #[dialog_common::test]
    async fn it_leaves_no_trace_when_the_remote_is_unreachable() {
        let (app, state, _lsp) = api_router_with_state(test_state().await);
        let (url, key) = unreachable_invite_url(64, 65).await;
        let before = snapshot(&state, &key).await;

        assert_eq!(
            post_join(&app, &url).await,
            StatusCode::SERVICE_UNAVAILABLE,
            "an unreachable remote is a retryable upstream failure",
        );

        let after = snapshot(&state, &key).await;
        assert_eq!(
            JoinSnapshot {
                authority: before.authority,
                ..after.clone()
            },
            before,
            "everything visible is untouched; only the inert candidate \
             chain may have been saved",
        );
        assert!(
            !after.replicas.iter().any(|entry| entry == &key),
            "the replica never enters the profile index",
        );
    }

    /// A remote-backed renewal fails the same way: an outage cannot
    /// mutate the existing roster or head.
    #[dialog_common::test]
    async fn it_leaves_an_existing_replica_untouched_when_renewal_remote_is_unavailable() {
        let (app, state, _lsp) = api_router_with_state(test_state().await);
        let (url, key) = handcrafted_invite_url(68, 69).await;
        assert_eq!(post_join(&app, &url).await, StatusCode::CREATED);
        let joined = snapshot(&state, &key).await;

        let (renewal, renewal_key) = unreachable_invite_url(68, 70).await;
        assert_eq!(renewal_key, key);
        assert_eq!(
            post_join(&app, &renewal).await,
            StatusCode::SERVICE_UNAVAILABLE
        );
        assert_eq!(snapshot(&state, &key).await, joined);
    }

    /// A renewal that fails validation must leave the replica it would
    /// have renewed exactly as it was.
    #[dialog_common::test]
    async fn it_leaves_an_existing_replica_untouched_when_a_renewal_is_rejected() {
        let (app, state, _lsp) = api_router_with_state(test_state().await);
        let (url, key) = handcrafted_invite_url(68, 69).await;
        assert_eq!(post_join(&app, &url).await, StatusCode::CREATED);
        let joined = snapshot(&state, &key).await;

        // A renewal of the same subject, but issued to someone else.
        let stranger = Ed25519Signer::import(&[98u8; 32]).await.unwrap();
        let (renewal, renewal_key) = targeted_invite_url(68, &stranger.did()).await;
        assert_eq!(renewal_key, key, "same subject, different audience");

        assert_eq!(post_join(&app, &renewal).await, StatusCode::FORBIDDEN);

        assert_eq!(
            snapshot(&state, &key).await,
            joined,
            "a rejected renewal changes nothing",
        );
    }

    // ----- classification -----

    /// The remote's typed refusal has to survive the pull's error chain,
    /// or a revoked invite reads as a flaky network and offers retry.
    #[dialog_common::test]
    fn it_reads_a_revoked_credential_out_of_the_pull_error_chain() {
        use dialog_capability::access::AuthorizeError;
        use dialog_effects::memory::MemoryError;
        use dialog_repository::{FetchRemoteBranchError, PullError, ResolveError};

        let refusal = PullError::FetchRemoteBranch(FetchRemoteBranchError::Resolve(
            ResolveError::from(MemoryError::Authorization(AuthorizeError::Revoked {
                subject: dialog_capability::did!("key:zSubject"),
                certificate: None,
                revocation: None,
            })),
        ));

        assert_eq!(
            super::classify_pull(&refusal).kind(),
            super::JoinFailureKind::Revoked,
        );
    }

    #[dialog_common::test]
    fn it_does_not_misreport_an_unrelated_forbidden_response_as_revocation() {
        use dialog_capability::access::AuthorizeError;
        use dialog_effects::memory::MemoryError;
        use dialog_repository::{FetchRemoteBranchError, PullError, ResolveError};

        let refusal =
            PullError::FetchRemoteBranch(FetchRemoteBranchError::Resolve(ResolveError::from(
                MemoryError::Authorization(AuthorizeError::CommandEscalation {
                    claimed: "/storage/put".to_string(),
                    authorized: "/storage/get".to_string(),
                }),
            )));
        assert_eq!(
            super::classify_pull(&refusal).kind(),
            super::JoinFailureKind::ClaimFailed,
        );
    }

    /// An unreachable remote is not a reason to update, and a space a newer
    /// version moved is not unreachable: trying again would fail for ever.
    #[dialog_common::test]
    fn it_asks_for_an_update_when_the_space_is_in_a_newer_format() {
        use dialog_corpus::DialogCorpusError;
        use dialog_repository::PullError;

        let kind = super::classify_pull(&PullError::from(DialogCorpusError::NewerFormat {
            level: 1,
            reads_up_to: 0,
        }))
        .kind();
        assert_eq!(kind, super::JoinFailureKind::Outdated);
        assert!(!kind.retryable());
        assert!(kind.message().contains("Update the app"));
    }

    /// A service that is merely unwell is retryable; only a refusal is
    /// terminal.
    #[dialog_common::test]
    fn it_reads_an_unwell_service_as_retryable() {
        use dialog_effects::Rejection;
        use dialog_effects::memory::MemoryError;
        use dialog_repository::{FetchRemoteBranchError, PullError, ResolveError};

        let outage = PullError::FetchRemoteBranch(FetchRemoteBranchError::Resolve(
            ResolveError::from(MemoryError::Rejected(Rejection::unavailable("unavailable"))),
        ));

        assert_eq!(
            super::classify_pull(&outage).kind(),
            super::JoinFailureKind::Unavailable,
        );
    }

    // ----- success and idempotence -----

    #[dialog_common::test]
    async fn it_joins_a_targeted_invite_issued_to_this_root() {
        let (app, state, _lsp) = api_router_with_state(test_state().await);
        let root_did = {
            let tonk = state.read().await;
            crate::router::identity::root_did(&tonk).await.unwrap()
        };
        let (url, key) = targeted_invite_url(74, &root_did).await;

        assert_eq!(post_join(&app, &url).await, StatusCode::CREATED);

        let memberships = content_memberships(&state, &key).await;
        assert!(
            memberships
                .iter()
                .any(|row| row.member.0 == root_did.this()),
            "a targeted join is recorded by root DID",
        );
    }

    /// A join is only visible once its content is installed, so the
    /// replica's card never sits at "installing".
    #[dialog_common::test]
    async fn it_indexes_a_joined_replica_as_initialized() {
        let (app, state, _lsp) = api_router_with_state(test_state().await);
        let (url, key) = handcrafted_invite_url(76, 77).await;

        assert_eq!(post_join(&app, &url).await, StatusCode::CREATED);

        let after = snapshot(&state, &key).await;
        assert!(after.replicas.iter().any(|entry| entry == &key));
        let subject: dialog_varsig::Did = key.parse().unwrap();
        let replica_entity = {
            let tonk = state.read().await;
            tonk_schema::Replica::new(tonk.profile.did(), subject)
                .this()
                .to_string()
        };
        let status = after
            .statuses
            .iter()
            .find(|(entity, _)| entity == &replica_entity)
            .map(|(_, status)| status.as_str());
        assert_eq!(
            status,
            Some(tonk_schema::Replica::INITIALIZED),
            "the visibility commit stamps initialized, never blank",
        );
    }

    /// Re-opening an invite link for a space this profile already holds
    /// must not re-route the authority its sync presigns with: the
    /// renewal saves the same account-rooted chain again, and the
    /// certificate walk (which never consults the clock, see
    /// [`crate::session`]) keeps one live route rather than choosing
    /// between two.
    #[dialog_common::test]
    async fn it_keeps_a_durable_members_authority_when_the_invite_is_reopened() {
        let (app, state, _lsp) = api_router_with_state(test_state().await);
        // Space storage is keyed by subject, not profile. Keep this fixture
        // distinct from members::tests (90, 91), which also commits a member.
        let (url, key) = handcrafted_invite_url(218, 219).await;
        let subject: dialog_varsig::Did = key.parse().unwrap();

        assert_eq!(post_join(&app, &url).await, StatusCode::CREATED);
        let durable = proof_window(&state, &subject).await;

        assert_eq!(post_join(&app, &url).await, StatusCode::OK);

        assert_eq!(
            proof_window(&state, &subject).await,
            durable,
            "re-opening the invite bounded the durable member's own authority",
        );
        assert_eq!(
            snapshot(&state, &key).await.members.len(),
            1,
            "re-opening the invite keeps one membership row",
        );
    }

    /// When the presign path's proof for `subject` lapses, if ever.
    async fn proof_window(
        state: &crate::router::AppState,
        subject: &dialog_varsig::Did,
    ) -> Option<u64> {
        let tonk = state.read().await;
        tonk.profile
            .access()
            .prove(dialog_capability::Subject::from(subject.clone()).attenuate(dialog_effects::Use))
            .audience(&tonk.operator)
            .perform(&tonk.operator)
            .await
            .expect("the durable member stays authorized")
            .duration
            .expiration
    }

    /// The second attempt at the same invite renews rather than
    /// duplicating: one replica, one membership row.
    #[dialog_common::test]
    async fn it_renews_rather_than_duplicating_a_repeated_attempt() {
        let (app, state, _lsp) = api_router_with_state(test_state().await);
        let (url, key) = handcrafted_invite_url(78, 79).await;

        assert_eq!(post_join(&app, &url).await, StatusCode::CREATED);
        let first = snapshot(&state, &key).await;
        assert_eq!(post_join(&app, &url).await, StatusCode::OK);
        let second = snapshot(&state, &key).await;

        assert_eq!(second, first, "a repeated join is idempotent");
        assert_eq!(second.members.len(), 1, "exactly one membership row");
        assert_eq!(
            second
                .replicas
                .iter()
                .filter(|entry| *entry == &key)
                .count(),
            1,
            "exactly one replica in the profile index",
        );
    }

    /// A device holding only its onboarding account joins the same way a
    /// registered one does; the membership just terminates at that
    /// account until accreditation re-roots it.
    #[dialog_common::test]
    async fn it_joins_under_the_onboarding_account_before_accreditation() {
        let (app, state, _lsp) = api_router_with_state(test_state_without_root().await);
        let (url, key) = handcrafted_invite_url(84, 85).await;

        assert_eq!(post_join(&app, &url).await, StatusCode::CREATED);

        // The membership terminates at the onboarding account, the same
        // shape a passkey root gives, so accreditation re-roots it from
        // the custodied invite seed rather than redoing the join.
        let onboarding = crate::onboarding::did(&*state.read().await)
            .await
            .expect("the onboarding account reads")
            .expect("the join minted the onboarding account")
            .this();
        let after = snapshot(&state, &key).await;
        assert!(after.authority, "the accepted authority proves");
        let subject: dialog_varsig::Did = key.parse().unwrap();
        let session_expires_at = state.read().await.session_expires_at;
        assert_eq!(
            proof_window(&state, &subject).await,
            Some(session_expires_at),
            "only the renewable browser session bounds a pre-account join; \
             there is no one-hour guest hop",
        );
        let memberships = content_memberships(&state, &key).await;
        assert!(
            memberships.iter().any(|row| row.member.0 == onboarding),
            "the membership is keyed on the onboarding account",
        );

        // The invite principal's key is held for the account the peer acts
        // for, which the sign-in handover re-issues to the passkey root
        // from, and the device keeps a copy of its own.
        let tonk = state.read().await;
        let invites: Vec<_> = dialog_repository::secrets::held_by(
            tonk.profile.state(),
            &tonk.profile.authority().await.unwrap(),
            &tonk.profile,
        )
        .await
        .unwrap()
        .into_iter()
        .filter(|(_, held)| held.kind == tonk_schema::SeedKind::Invite.held())
        .collect();
        assert_eq!(invites.len(), 1, "one held invite principal");
        assert!(
            tonk.profile.holds_key(&invites[0].0).await.unwrap(),
            "the device keeps its copy"
        );
    }

    /// Rebuild all worker state from durable storage after an onboarding
    /// join, as a reboot does: the membership reopens from what the profile
    /// kept, proven under the newly issued in-memory session grant. This
    /// fixture has no remote: it verifies local content and the real
    /// storage proof, while network replication needs a served fixture.
    #[dialog_common::test]
    async fn it_reopens_an_onboarding_membership_after_a_reboot() {
        let (name, registry, profile_did, operator_did, account, key, before, revision) = {
            let fixture = test_state_without_root().await;
            let initial = crate::worker::boot_state(
                fixture.storage.clone(),
                fixture.profile_name.clone(),
                fixture.profile.clone(),
                fixture.registry.clone(),
            )
            .await
            .unwrap();
            drop(fixture);
            let (app, state, _lsp) = api_router_with_state(initial);
            let (url, key) = handcrafted_invite_url(86, 87).await;
            assert_eq!(post_join(&app, &url).await, StatusCode::CREATED);
            let before = snapshot(&state, &key).await;
            let subject = key.parse().unwrap();
            assert_eq!(
                proof_window(&state, &subject).await,
                Some(state.read().await.session_expires_at)
            );
            let tonk = state.read().await;
            let account = crate::onboarding::did(&tonk).await.unwrap().unwrap();
            let branch = dialog_repository::Repository::from(tonk.profile.credential().clone())
                .branch(dialog_repository::ACCESS_BRANCH)
                .open()
                .perform(&tonk.operator)
                .await
                .unwrap();
            (
                tonk.profile_name.clone(),
                tonk.registry.clone(),
                tonk.profile.did(),
                tonk.operator.did(),
                account,
                key,
                before,
                branch.revision(),
            )
        };
        let (_, profile) =
            crate::device::open_profile_at(&name, dialog_effects::storage::Directory::Profile)
                .await
                .unwrap();
        assert_eq!(profile.did(), profile_did);
        // Isolate session construction from boot's legitimate meta work.
        let session = crate::session::open(&profile).await.unwrap();
        let branch = dialog_repository::Repository::from(profile.credential().clone())
            .branch(dialog_repository::ACCESS_BRANCH)
            .open()
            .perform(&session.operator)
            .await
            .unwrap();
        assert_eq!(branch.revision(), revision);
        drop(branch);
        drop(session);
        let rebuilt = crate::worker::boot_state(profile.storage().clone(), name, profile, registry)
            .await
            .unwrap();
        // The operator key is derived from the profile and its access
        // branch, so a reboot signs as the same operator; only the grant
        // authorizing it is new, which the proof windows below check.
        assert_eq!(rebuilt.operator.did(), operator_did);
        assert_eq!(
            crate::onboarding::did(&rebuilt).await.unwrap(),
            Some(account)
        );
        let (_app, state, _lsp) = api_router_with_state(rebuilt);
        assert_eq!(snapshot(&state, &key).await, before);
        assert_eq!(content_memberships(&state, &key).await.len(), 1);
        assert_eq!(
            proof_window(&state, &key.parse().unwrap()).await,
            Some(state.read().await.session_expires_at)
        );
    }

    /// A local-only invite has no remote to prove, so it commits on
    /// cryptographic verification alone — and still lands its roster.
    #[dialog_common::test]
    async fn it_joins_a_local_only_invite_without_a_remote() {
        let (app, state, _lsp) = api_router_with_state(test_state().await);
        let (url, key) = handcrafted_invite_url(80, 81).await;

        assert_eq!(post_join(&app, &url).await, StatusCode::CREATED);

        let after = snapshot(&state, &key).await;
        assert_eq!(after.members.len(), 1);
        assert_eq!(after.roles.len(), 1, "the claimer is stamped a member");
    }

    /// Classifying a remote's refusal as a revocation is a read: it reports
    /// what sync should say and erases nothing locally.
    ///
    /// Scope, because the old name for this test (`it_keeps_joined_data_
    /// readable_after_the_invite_is_revoked`) claimed far more than the body
    /// checks. The invite here is local-only, nothing is actually revoked,
    /// and the two snapshots bracket a constant comparison — so what is
    /// pinned is that a durable join lands and that classification has no
    /// side effects. It is not evidence that a revoked member can still read
    /// a space.
    ///
    /// That stronger property no longer holds unconditionally anyway. A
    /// remote-backed join replicates lazily — the pull adopts the remote
    /// head by reference and blocks hydrate as reads touch them — so a
    /// revoked replica retains what it happened to read, not a whole copy.
    /// Access control is unchanged — the access service still refuses a
    /// revoked credential — but local durability after revocation is a
    /// consequence of what was read, not a guarantee.
    ///
    /// Proving the stronger property would need a working remote, which no
    /// fixture here has: every invite is either remote-less or points at an
    /// unreachable host.
    #[dialog_common::test]
    async fn it_leaves_local_state_untouched_when_a_refusal_is_classified() {
        let (app, state, _lsp) = api_router_with_state(test_state().await);
        let (url, key) = handcrafted_invite_url(82, 83).await;
        assert_eq!(post_join(&app, &url).await, StatusCode::CREATED);
        let joined = snapshot(&state, &key).await;

        // A later refusal from the remote classifies as revoked, and
        // classification alone touches nothing local.
        assert_eq!(
            super::JoinFailureKind::Revoked.as_str(),
            "revoked",
            "the revoked classification is what sync reports",
        );

        assert_eq!(
            snapshot(&state, &key).await,
            joined,
            "classifying a refusal wrote nothing",
        );
    }

    /// The content gate a remote-backed join runs before installing a
    /// revision. Every other test here joins a handcrafted local invite,
    /// which carries no access service, so `needs_remote_authorization` is
    /// false and this gate never runs — which is how it shipped broken.
    ///
    /// The fixture declares the space model through the real evaluate path
    /// rather than hand-asserting the claims a concept is made of. That
    /// matters more than brevity here: hand-asserting would encode this
    /// test's belief about how a concept is stored, and a wrong belief about
    /// exactly that is the bug being fixed.
    #[dialog_common::test]
    async fn it_accepts_content_whose_space_model_is_a_declared_concept() {
        use dialog_repository::{Branch, Repository, RepositoryExt as _};

        let (app, state, _lsp) = api_router_with_state(test_state().await);
        let response = app
            .oneshot(
                Request::builder()
                    .uri("/api/repository/validate-content")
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
        let info: crate::router::RepositoryInfo = serde_json::from_slice(&body).unwrap();
        let repo = info.name;

        // The repository's own identity, asserted the way
        // `run_rename_repository` does — the typed schema struct owns the
        // storage shape, so the fixture states no opinion about it.
        {
            use dialog_repository::{Branch, Repository, RepositoryExt as _};
            let tonk = state.read().await;
            let repository: Repository = tonk
                .profile
                .space(&repo)
                .load()
                .perform(&tonk.operator)
                .await
                .expect("repo loads");
            let content: Branch = repository
                .branch("main")
                .open()
                .perform(&tonk.operator)
                .await
                .expect("content branch opens");
            content
                .transaction()
                .assert(tonk_schema::RepositoryName {
                    this: repository.did().this(),
                    name: tonk_schema::domain::repo::Name("Untitled".to_string()),
                })
                .commit()
                .publish()
                .perform(&tonk.operator)
                .await
                .expect("the repository name commits");
        }

        // What core ships for a space without a home of its own: the canvas,
        // and the name the space route mounts.
        const SPACE_MODEL: &str = r#"
(concept :tonk/blank :the xyz.tonk/blank :as {:subject entity})
(concept :name/referent :the db.name/referent :as entity)
(assert (id:tonk/space :name/referent :xyz.tonk/blank))
"#;
        {
            let guard = state.read().await;
            let branch = guard.reactor.repository(&repo).branch("main");
            crate::router::evaluate::write_on(&guard, branch, SPACE_MODEL.to_owned()).await;
        }

        let tonk = state.read().await;
        let repository: Repository = tonk
            .profile
            .space(&repo)
            .load()
            .perform(&tonk.operator)
            .await
            .expect("repo loads");
        let content: Branch = repository
            .branch("main")
            .open()
            .perform(&tonk.operator)
            .await
            .expect("content branch opens");

        super::validate_content(&content, &tonk.operator, &repository.did())
            .await
            .expect("content carrying a declared space model is joinable");
    }
}

#[cfg(all(test, not(all(target_arch = "wasm32", target_os = "unknown"))))]
mod renewal_tests {
    use axum::extract::{Path, State};
    use axum::{Extension, Json};
    use dialog_repository::RepositoryExt as _;
    use dialog_ucan::UcanCertificate;
    use dialog_ucan_core::DelegationChain;
    use dialog_varsig::Did;
    use ipld_core::cid::Cid;

    use crate::router::AppState;

    /// Pull the member's replica of `key` from the service, the way a sync
    /// tick does.
    async fn pull(member: &AppState, key: &str) -> Result<(), String> {
        let member = member.read().await;
        let branch = member
            .profile
            .space(key)
            .load()
            .perform(&member.operator)
            .await
            .expect("the member's replica loads")
            .branch("main")
            .open()
            .perform(&member.operator)
            .await
            .expect("the member's branch opens");
        branch
            .pull(dialog_repository::Download::MinimalRanges)
            .perform(&member.operator)
            .await
            .map(|_| ())
            .map_err(|error| error.to_string())
    }

    /// The certificates the member's device proves `key` with now.
    async fn proof(member: &AppState, key: &str) -> Vec<UcanCertificate> {
        let member = member.read().await;
        let subject: Did = key.parse().expect("the key is the subject");
        member
            .profile
            .access()
            .prove(dialog_capability::Subject::from(subject).attenuate(dialog_effects::Use))
            .audience(&member.operator)
            .perform(&member.operator)
            .await
            .expect("the member proves the space")
            .proofs
    }

    fn cid(certificate: &UcanCertificate) -> Cid {
        DelegationChain::new(certificate.0.clone()).proof_cids()[0]
    }

    /// Whether the member's device still retains the certificate `target`.
    async fn retains(member: &AppState, target: Cid) -> bool {
        let member = member.read().await;
        member
            .operator
            .state()
            .delegations()
            .retained(target)
            .perform(&member.operator)
            .await
            .expect("the retained certificates read")
            .is_some()
    }

    /// A member whose link was revoked before the access service kept the
    /// signed revocation is let back in by a fresh link, reliably. Such a
    /// refusal carries no document, so nothing drops the revoked chain on
    /// refusal; the renewal itself has to, or the member's device keeps
    /// it beside the new chain and every proof that happens to try it
    /// first is refused.
    #[dialog_common::test]
    async fn it_drops_a_chain_revoked_without_a_document_when_the_member_claims_a_new_link() {
        // A service that records revocations bare, as every one did
        // before it kept the signed document.
        let (tonk, service, root, remote) =
            crate::router::account_state::tests::ready_account_state_with(
                None,
                tonk_access_service::helpers::AccessServiceSettings {
                    drop_revocation_documents: true,
                    ..Default::default()
                },
            )
            .await;
        let grant =
            tonk_identity::delegation::mint_device_delegation(root.clone(), &tonk.profile.did())
                .await
                .expect("the device grant mints");
        crate::router::identity::persist_root(
            &tonk,
            tonk_worker_api::SaveRootRequest {
                credential_id: "renewal-test".to_string(),
                delegation_hex: hex::encode(grant.to_bytes().expect("the grant serializes")),
                passkey: None,
                encryption_key: None,
            },
        )
        .await
        .expect("the root persists");
        let state: AppState = std::sync::Arc::new(crate::StateLock::new(tonk));
        let key = super::super::repository::create_space_inner(&state, "Renewed", None)
            .await
            .expect("the space creates");
        super::super::repository::enable_sync_inner(&state, &key, &remote)
            .await
            .expect("the remote attaches");
        {
            let tonk = state.read().await;
            tonk.reactor
                .repository(&key)
                .branch("main")
                .acquire(&tonk.operator)
                .await
                .expect("content branch opens")
                .handle()
                .push()
                .perform(&tonk.operator)
                .await
                .expect("the content reaches the service");
        }

        let origin = crate::axum::RequestOrigin::parse("https://local.example/")
            .unwrap_or_else(|_| panic!("the origin parses"));
        let mint = || async {
            let Json(response) = super::super::create_invite::create_invite(
                State(state.clone()),
                Path(key.clone()),
                Extension(origin.clone()),
                axum::body::Bytes::new(),
            )
            .await
            .expect("the founder mints an invite");
            response.url().to_string()
        };

        let member = crate::router::command::tests::native::test_state().await;
        let first = mint().await;
        {
            let member = member.read().await;
            let joined = super::join_invite(&member, &first)
                .await
                .expect("the member joins");
            assert!(!joined.renewed, "the first join installs a replica");
        }
        pull(&member, &key)
            .await
            .expect("a member reads the space it joined");
        let Json(rows) = super::super::revoke_invite::list(State(state.clone()), Path(key.clone()))
            .await
            .expect("the invitations list");
        assert_eq!(rows.len(), 1, "one invitation is live: {rows:?}");
        let target: Cid = rows[0].target_cid.parse().expect("the target is a CID");
        // The member proves through the invite hop the founder will revoke,
        // and the hop its claim added below it, from the invite's
        // principal to the member's account.
        let held = proof(&member, &key).await;
        let invite = held
            .iter()
            .find(|certificate| cid(certificate) == target)
            .expect("the member proves through the invite hop it claimed");
        let claim = cid(held
            .iter()
            .find(|certificate| certificate.0.issuer() == invite.0.audience())
            .expect("the member's claim hop sits below the invite hop"));
        // This access service records a revocation without its signed
        // document, as every one did before it kept them: the refusal
        // names the hop but cannot prove it was revoked.
        let Json(receipt) = super::super::revoke_invite::revoke(
            State(state.clone()),
            Path((key.clone(), target.to_string())),
        )
        .await
        .expect("the founder revokes the link");
        assert!(
            receipt.recorded,
            "the access service records the revocation"
        );
        assert!(
            pull(&member, &key).await.is_err(),
            "revoking the link cuts off the member who joined through it"
        );
        assert!(
            retains(&member, claim).await,
            "a refusal without the revocation document drops nothing"
        );

        let second = mint().await;
        {
            let member = member.read().await;
            let rejoined = super::join_invite(&member, &second)
                .await
                .expect("the member claims the new link");
            assert!(rejoined.renewed, "the replica is still here");
        }
        // Which retained chain a proof tries first is not fixed, so
        // reading again alone could pass by luck. What makes it reliable
        // is that the hop admitting the member through the revoked link is
        // gone, so no proof can reach the revoked hop above it.
        assert!(
            !retains(&member, claim).await,
            "the renewal retracts the hop the revoked link admitted the member through"
        );
        assert!(
            !proof(&member, &key)
                .await
                .iter()
                .map(cid)
                .any(|hop| hop == target),
            "the member no longer proves through the revoked hop"
        );
        pull(&member, &key)
            .await
            .expect("a member let back in reads the space again");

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
mod outcome_tests {
    use crate::router::command::tests::native::test_state;
    use crate::router::{CommandEnv, CommandOrigin};

    /// A link whose invite cannot be read fails the join with the fixed
    /// copy for a malformed link, and never the link itself.
    #[dialog_common::test]
    async fn a_join_with_an_unreadable_invite_fails_with_the_fixed_copy() {
        let state = test_state().await;
        let env = CommandEnv::new(state.clone(), CommandOrigin::default());
        let url = "https://tonk.test/join?access=not-a-delegation#secret-seed";
        let command = tonk_schema::command::Join {
            this: "command:join-test".parse().unwrap(),
            url: url.to_owned(),
        };
        let outcome =
            dialog_capability::Provider::<tonk_schema::command::Join>::execute(&env, command).await;
        assert!(
            matches!(&outcome, Err(failure) if failure.0 == tonk_worker_api::JoinFailureKind::Malformed.message()),
            "{outcome:?}"
        );
    }

    /// A bare `/join` visit redeems nothing, which is not a failure.
    #[dialog_common::test]
    async fn a_bare_join_visit_is_done() {
        let state = test_state().await;
        let env = CommandEnv::new(state.clone(), CommandOrigin::default());
        let command = tonk_schema::command::Join {
            this: "command:join-test".parse().unwrap(),
            url: "https://tonk.test/join".to_owned(),
        };
        let outcome =
            dialog_capability::Provider::<tonk_schema::command::Join>::execute(&env, command).await;
        assert_eq!(outcome, tonk_schema::invocation::Done::nothing());
    }
}

/// What a join does with content an earlier release wrote. Native only, as
/// its fixture is.
#[cfg(all(test, not(target_arch = "wasm32")))]
mod earlier_release_tests {
    use dialog_repository::RepositoryExt as _;
    use tonk_schema::prelude::DidExt as _;

    use crate::router::command::tests::native::test_state;
    use crate::router::transact::tests::space_of_an_earlier_release;

    /// The content of 0.5 can't be checked by 0.6's names before it is moved,
    /// so a join has it moved first. Where nobody asked for that it is left
    /// as it is, and the join goes on, for the space's page is where it is
    /// asked.
    #[dialog_common::test]
    async fn it_takes_in_a_space_that_waits_to_be_converted_as_it_is() {
        let _trial = dialog_reactor::trial::helpers::as_of(dialog_reactor::trial::Build::Trial);
        let state = test_state().await;
        let space = space_of_an_earlier_release(&state).await;
        let tonk = state.read().await;
        let open = async || {
            let space = tonk.profile.space(space.to_string()).load();
            let space = space.perform(&tonk.operator).await.unwrap();
            let main = space.branch("main").open();
            main.perform(&tonk.operator).await.unwrap()
        };
        let (branch, before) = (open().await, open().await.revision());
        // The page that follows the link reads the space before it is here.
        let query = crate::helpers::named_concept_wire_query();
        let query: crate::reactor::Query = serde_json::from_value(query).unwrap();
        let page = tonk.reactor.repository(space.repo_key()).branch("main");
        let page = page.subscribe(query.into_concept_query().unwrap());
        let mut page = page.perform(&tonk.operator).await.unwrap();

        let moved = super::move_content(&tonk, &branch, &space).await.unwrap();
        assert!(!moved);
        let ended = async { while page.recv().await.is_some() {} };
        let ended = tokio::time::timeout(std::time::Duration::from_secs(10), ended).await;
        ended.expect("its stream ends, and it asks again");
        assert_eq!(open().await.revision(), before, "nothing was written");

        crate::router::library::convert_space(&space);
        let moved = super::move_content(&tonk, &branch, &space).await.unwrap();
        assert!(moved);
        assert_ne!(branch.revision(), before, "the join goes on from the move");
        assert!(!branch.needs_migration(&tonk.operator).await.unwrap());
    }

    /// The link of a space that is here and waits is followed again: the
    /// remote is asked, so a link it doesn't serve is still refused, and what
    /// others wrote meanwhile isn't merged into it.
    #[dialog_common::test]
    async fn it_asks_the_remote_and_merges_nothing_into_a_space_that_waits() {
        let _trial = dialog_reactor::trial::helpers::as_of(dialog_reactor::trial::Build::Trial);
        let state = test_state().await;
        let space = space_of_an_earlier_release(&state).await;
        let tonk = state.read().await;
        let here = tonk.profile.space(space.to_string()).load();
        let here = here.perform(&tonk.operator).await.unwrap();
        let open = async |name: &str| {
            let branch = here.branch(name).open();
            branch.perform(&tonk.operator).await.unwrap()
        };
        let main = open("main").await;
        let before = main.revision();

        let refused = super::pull_upstream(&tonk, &main).await;
        let kind = refused.map_err(|failure| failure.kind);
        assert_eq!(kind, Err(super::JoinFailureKind::Unavailable));

        let far = open("far").await;
        let note = dialog_query::the!("xyz.garden.note/text").of("note:1".parse().unwrap());
        let written = far.transaction().assert(note.is("theirs".to_owned()));
        let written = written.commit().perform(&tonk.operator).await.unwrap();
        written.publish().perform(&tonk.operator).await.unwrap();
        main.set_upstream(&far)
            .perform(&tonk.operator)
            .await
            .unwrap();
        super::pull_upstream(&tonk, &main).await.unwrap();
        assert_eq!(open("main").await.revision(), before);

        crate::router::library::convert_space(&space);
        super::pull_upstream(&tonk, &main).await.unwrap();
        assert_ne!(open("main").await.revision(), before);
    }
}
