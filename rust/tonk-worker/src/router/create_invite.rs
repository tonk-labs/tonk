//! `POST /api/repository/:repo/invite`: mint an invite URL for a repo.
//!
//! Two modes, distinguished by whether the request body names an
//! `audience` DID:
//!
//! - **audience-scoped** — body `{ "audience": "did:key:..." }`: only
//!   that identity can claim. Response tagged `"scoped"`, echoes the DID.
//! - **audience-open** (default) — body absent or `{}`: generates an
//!   ephemeral Ed25519 key, embeds its seed in the URL fragment. Any
//!   redeemer can claim by redelegating from the ephemeral key.
//!
//! `base_url` controls the minted URL's prefix — typically
//! `<window.origin>/join` from the UI so links open against the minting
//! deployment rather than production.
//! Every returned link also carries the organic channel and a hashed space
//! token used by the page-side, closed PostHog attribution schema.

use ::axum::{
    Extension, Json,
    body::Bytes,
    extract::{Path, State},
};
use dialog_capability::Subject;
use dialog_credentials::{Ed25519Signer, key::KeyExport};
use dialog_effects::{Use, method};
use dialog_repository::{RepositoryExt as _, SiteAddress, Upstream};
use dialog_ucan::UcanDelegation;
use dialog_ucan_core::time::Timestamp;
use dialog_varsig::Principal;
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
use tokio::sync::oneshot;
use tonk_common::log;
use tonk_handler_macros::wasm_compat;
use tonk_invite::{Invite, InviteAudience, Ticket, home_address_meta, shortcut::ShortcutRequest};
use tonk_schema::{Invitation, InvitationExecution, InvitationListed, InvitationMinted};
use tonk_worker_api::PasslinkRole;
use url::Url;

pub use tonk_worker_api::{CreateInviteRequest, CreateInviteResponse};

use super::AppState;
use crate::{TonkWorkerError, axum::RequestOrigin};

/// Name of the content branch on a repository — the branch that syncs
/// across replicas, where roster/governance facts must live.
const CONTENT_BRANCH: &str = "main";

/// Generate an ephemeral Ed25519 signer and the seed it was made from.
///
/// The seed is what the invite URL carries, and only a signer generated
/// as [`Extractable`] can give it back: a sealed one exports opaque
/// handles on wasm. The signer handed on is sealed, imported from that
/// seed, so nothing downstream holds an extractable key.
///
/// [`Extractable`]: dialog_credentials::Extractable
pub(crate) async fn generate_ephemeral() -> Result<(Ed25519Signer, [u8; 32]), TonkWorkerError> {
    use dialog_credentials::Extractable;
    use dialog_credentials::key::ExtractableKey;

    let extractable = <Ed25519Signer<Extractable> as ExtractableKey>::generate()
        .await
        .map_err(|e| TonkWorkerError::Internal(format!("failed to generate ephemeral key: {e}")))?;
    let exported = ExtractableKey::export(&extractable)
        .await
        .map_err(|e| TonkWorkerError::Internal(format!("failed to export ephemeral key: {e}")))?;

    let seed: [u8; 32] = match exported {
        KeyExport::Extractable(bytes) => bytes.as_slice().try_into().map_err(|_| {
            TonkWorkerError::Internal(format!(
                "ephemeral seed has unexpected length {}, want 32",
                bytes.len()
            ))
        })?,
        #[allow(unreachable_patterns)]
        other => {
            return Err(TonkWorkerError::Internal(format!(
                "ephemeral key export returned an unexpected variant ({other:?}); \
                 expected KeyExport::Extractable so the seed can be embedded in the invite URL"
            )));
        }
    };
    let signer = Ed25519Signer::import(&seed)
        .await
        .map_err(|e| TonkWorkerError::Internal(format!("failed to import ephemeral key: {e}")))?;

    Ok((signer, seed))
}

/// Mint an invite URL for `repo`.
#[wasm_compat]
pub async fn create_invite(
    State(state): State<AppState>,
    Path(repo_name): Path<String>,
    Extension(origin): Extension<RequestOrigin>,
    body_bytes: Bytes,
) -> Result<Json<CreateInviteResponse>, TonkWorkerError> {
    log!("POST /api/repository/{}/invite", repo_name);

    // Parse inline so JSON errors become structured `Router` (400) rather
    // than axum's default plain-text `JsonRejection`.
    let request: CreateInviteRequest = if body_bytes.is_empty() {
        CreateInviteRequest::default()
    } else {
        serde_json::from_slice(&body_bytes)
            .map_err(|e| TonkWorkerError::Router(format!("Invalid request body: {e}")))?
    };

    mint_invite(state, repo_name, origin, request, None, None).await
}

/// Highest passlink role this device can grant on this space.
#[wasm_compat]
pub async fn share_role(
    State(state): State<AppState>,
    Path(repo): Path<String>,
) -> Result<Json<Option<PasslinkRole>>, TonkWorkerError> {
    let role = device_role(&state, &repo).await?;
    Ok(Json(role.filter(|role| *role != PasslinkRole::Read)))
}

/// The broadest space capability the active device can prove.
#[wasm_compat]
pub async fn effective_role(
    State(state): State<AppState>,
    Path(repo): Path<String>,
) -> Result<Json<Option<PasslinkRole>>, TonkWorkerError> {
    Ok(Json(device_role(&state, &repo).await?))
}

async fn device_role(
    state: &AppState,
    repo: &str,
) -> Result<Option<PasslinkRole>, TonkWorkerError> {
    let tonk = state.read().await;
    let repository = tonk
        .profile
        .space(repo)
        .load()
        .perform(&tonk.operator)
        .await
        .map_err(|e| TonkWorkerError::NotFound(format!("space '{repo}': {e}")))?;
    let subject = Subject::from(repository.did());
    let access = tonk.profile.access();
    let role = if access
        .claim(subject.clone())
        .perform(&tonk.operator)
        .await
        .is_ok()
    {
        Some(PasslinkRole::Admin)
    } else if access
        .claim(subject.clone().attenuate(Use))
        .perform(&tonk.operator)
        .await
        .is_ok()
    {
        Some(PasslinkRole::Write)
    } else if access
        .claim(subject.attenuate(Use).attenuate(method::Get))
        .perform(&tonk.operator)
        .await
        .is_ok()
    {
        Some(PasslinkRole::Read)
    } else {
        None
    };
    Ok(role)
}

/// Mint an agent handoff for the current browser account, never the space owner.
#[cfg(all(test, target_arch = "wasm32", target_os = "unknown"))]
pub(crate) async fn create_agent_handoff(
    state: AppState,
    repo_name: String,
    origin: RequestOrigin,
) -> Result<(CreateInviteResponse, super::identity::LocalRoot), TonkWorkerError> {
    let account = super::identity::local_root(&*state.read().await).await?;
    let request = CreateInviteRequest {
        recipient_root: Some(account.root_did.clone()),
        ..Default::default()
    };
    let Json(response) =
        mint_invite(state, repo_name, origin, request, Some(&account), None).await?;
    Ok((response, account))
}

pub(super) async fn mint_invite(
    state: AppState,
    repo_name: String,
    origin: RequestOrigin,
    request: CreateInviteRequest,
    expected: Option<&super::identity::LocalRoot>,
    delivery: Option<&str>,
) -> Result<Json<CreateInviteResponse>, TonkWorkerError> {
    let shorten_explicitly = request.base_url.is_some();
    let base_url = match request.base_url.clone() {
        Some(base_url) => base_url,
        None => origin
            .url()
            .join("join")
            .map_err(|error| TonkWorkerError::Internal(error.to_string()))?,
    };

    // A link that replaces an open one lists in its place, so a reset
    // default passlink stays the default. Read before the guard below:
    // listing takes the state itself.
    if request.is_default
        && (request.role != PasslinkRole::Write
            || request.expires_at.is_some()
            || request.recipient_root.is_some())
    {
        return Err(TonkWorkerError::Router(
            "The default passlink must be an open write link without an expiry.".into(),
        ));
    }
    let (place, role, expires_at, is_default) = match request.replaces.as_deref() {
        None => {
            if request.is_default {
                let Json(rows) =
                    super::revoke_invite::list(State(state.clone()), Path(repo_name.clone()))
                        .await?;
                if rows.iter().any(|row| row.is_default) {
                    return Err(TonkWorkerError::Conflict(
                        "This space already has a default passlink.".into(),
                    ));
                }
            }
            (None, request.role, request.expires_at, request.is_default)
        }
        Some(target) => {
            let Json(listed) =
                super::revoke_invite::list(State(state.clone()), Path(repo_name.clone())).await?;
            let replaced = listed
                .iter()
                .find(|row| {
                    row.target_cid == target && row.kind == tonk_worker_api::InvitationKind::Open
                })
                .ok_or_else(|| {
                    TonkWorkerError::Router(format!(
                        "the link {target} to replace is not an open link of this space"
                    ))
                })?;
            (
                Some(replaced.place()),
                replaced.role,
                replaced.expires_at,
                replaced.is_default,
            )
        }
    };

    let tonk = state.read().await;

    if let Some(expected) = expected {
        let current = super::identity::local_root(&tonk).await?;
        if current.root_did != expected.root_did || current.bytes != expected.bytes {
            return Err(TonkWorkerError::Conflict(
                "browser account changed while creating the handoff; try again".into(),
            ));
        }
    }

    if super::account::provider(&tonk).await.is_none() {
        return Err(TonkWorkerError::Forbidden(
            "create an account or log in before sharing".into(),
        ));
    }

    let repository = tonk
        .profile
        .space(&repo_name)
        .load()
        .perform(&tonk.operator)
        .await
        .map_err(|e| {
            TonkWorkerError::NotFound(format!("Repository '{}' not found: {}", repo_name, e))
        })?;

    let (audience_did, audience) = match request.recipient_root {
        Some(did) => (did, InviteAudience::Scoped),
        None => {
            let (signer, seed) = generate_ephemeral().await?;
            (signer.did(), InviteAudience::Open { seed })
        }
    };

    let remote = match resolve_remote_url(&tonk, &repository).await? {
        RemoteRequirement::Ready(remote) => remote,
        RemoteRequirement::Refused(reason) => {
            let reason = explain_refusal(&tonk, reason).await;
            return Err(TonkWorkerError::Conflict(format!(
                "cannot mint an invite for '{repo_name}': {} ({})",
                reason.detail(),
                reason.code()
            )));
        }
    };

    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    if expected.is_some()
        && super::repository::remote_is_own_service(&tonk, remote.access_url.as_str()).await
        && !super::customer::space_provider_recorded(&tonk, &repository.did()).await
    {
        match super::repository::provision_space_consumer(&tonk, &repository.did()).await {
            Ok(()) => {}
            Err(error @ TonkWorkerError::Upstream { .. })
                if !super::customer::is_retryable(&error) =>
            {
                return Err(error);
            }
            // Match ordinary sharing: a member may lack the owner's local
            // provisioning credential. Only a terminal service refusal is
            // authoritative; missing local billing state is not a denial.
            Err(error) => log!("agent handoff provisioning skipped: {error}"),
        }
    }

    // The leaf is signed with the space's upstream in its `home.address`
    // meta and — when one has hydrated here — its display name in
    // `space.name`, so both ride inside the signed grant: the endpoint
    // because the grant and the address must not be swappable
    // independently, the name as the invitation's historical fact ("you
    // were invited to a space called X", true after any rename).
    let mut meta = home_address_meta(&remote.access_url);
    // Bind the sender to this account's identity authority, independently of
    // the original space owner at the beginning of a reshared proof chain.
    let account = super::identity::local_root(&tonk).await?;
    meta.extend(tonk_invite::inviter_meta(&account.root_did));
    if let Some(id) = delivery {
        if !tonk_invite::delivery::valid_id(id) || !matches!(audience, InviteAudience::Scoped) {
            return Err(TonkWorkerError::Router("invalid email invitation".into()));
        }
        meta.insert(
            tonk_invite::delivery::DELIVERY_ID.into(),
            ipld_core::ipld::Ipld::String(id.into()),
        );
    }
    if let Some(name) =
        super::repository::repository_display_name(&tonk, &repository, &repo_name).await
    {
        meta.extend(tonk_invite::space_name_meta(&name));
    }
    // Even a read passlink can only be issued by someone who can share.
    let access = tonk.profile.access();
    let subject = Subject::from(repository.did());
    let deadline = expires_at
        .map(|seconds| {
            let deadline = Timestamp::try_from(i128::from(seconds))
                .map_err(|_| TonkWorkerError::Router("invalid passlink expiry".into()))?;
            if deadline <= Timestamp::now() {
                return Err(TonkWorkerError::Router(
                    "passlink expiry must be in the future".into(),
                ));
            }
            Ok(deadline)
        })
        .transpose()?;
    let delegation: UcanDelegation = match role {
        PasslinkRole::Read => {
            access
                .claim(subject.clone().attenuate(Use))
                .perform(&tonk.operator)
                .await
                .map_err(|_| {
                    TonkWorkerError::Forbidden("write access is required to make a passlink".into())
                })?;
            let claim = access.claim(subject.attenuate(Use).attenuate(method::Get));
            let claim = if let Some(deadline) = deadline {
                claim.expires(deadline)
            } else {
                claim
            };
            claim
                .delegate(audience_did.clone())
                .meta(meta)
                .perform(&tonk.operator)
                .await
        }
        PasslinkRole::Write => {
            let claim = access.claim(subject.attenuate(Use));
            let claim = if let Some(deadline) = deadline {
                claim.expires(deadline)
            } else {
                claim
            };
            claim
                .delegate(audience_did.clone())
                .meta(meta)
                .perform(&tonk.operator)
                .await
        }
        PasslinkRole::Admin => {
            let claim = access.claim(subject);
            let claim = if let Some(deadline) = deadline {
                claim.expires(deadline)
            } else {
                claim
            };
            claim
                .delegate(audience_did.clone())
                .meta(meta)
                .perform(&tonk.operator)
                .await
        }
    }
    .map_err(|e| {
        TonkWorkerError::Forbidden(format!("cannot delegate the requested access: {e}"))
    })?;

    let invite = Invite::new(
        delegation.into_chain(),
        audience,
        Some(remote.access_url.clone()),
    )
    .await
    .map_err(|e| TonkWorkerError::Internal(format!("failed to assemble invite: {e}")))?;

    if is_default && invite.chain.expiration().is_some() {
        return Err(TonkWorkerError::Forbidden(
            "A default passlink requires space access without an expiry.".into(),
        ));
    }
    record_invite(&tonk, &repo_name, &invite, place, is_default).await?;

    // An open invite's grant waits in the space as the ephemeral key's
    // ticket, and the link names only the space and the key's seed, on
    // the host serving the space: that is where the recipient claims it.
    // A scoped invite is addressed to a principal the recipient already
    // holds, so its chain rides in `access=`, and so does an open one
    // whose ticket the space did not keep (see `issue_ticket`).
    let ticket_link = match &invite.audience {
        InviteAudience::Open { seed } => {
            issue_ticket(&tonk, &remote.access_url, &invite.chain, *seed).await
        }
        InviteAudience::Scoped => None,
    };
    let url_str = match ticket_link {
        Some(link) => link,
        None => invite
            .to_url(base_url.as_str())
            .map_err(|e| TonkWorkerError::Router(format!("failed to serialize invite URL: {e}")))?,
    };
    let url_str =
        tonk_analytics::launch::space_referral_url(&url_str, &repo_name).map_err(|e| {
            TonkWorkerError::Internal(format!("failed to add invite referral attribution: {e}"))
        })?;

    // Shorten against the link's own origin — the only origin that can
    // serve the relative redirect back — when the caller supplied it
    // (the UI always sends `window.origin`). The long URL is fully
    // functional, so a failed PUT degrades to it rather than failing
    // the mint. The hardcoded default base is never PUT to, keeping
    // tests and offline mints network-free.
    // An account can recover an open link for its entire lifetime. A shortcut
    // can expire independently of that grant, so retain the canonical URL.
    let url_str = if shorten_explicitly && matches!(&invite.audience, InviteAudience::Scoped) {
        match shorten(&url_str).await {
            Ok(short) => short,
            Err(e) => {
                log!("invite shortcut failed; using the full URL: {e}");
                url_str
            }
        }
    } else {
        url_str
    };
    let url = Url::parse(&url_str).map_err(|e| {
        TonkWorkerError::Internal(format!(
            "invite URL serializer produced an unparseable value: {e}"
        ))
    })?;

    log!(
        "Minted invite for repo '{}' audience {}",
        repo_name,
        audience_did,
    );

    let response = match invite.audience {
        InviteAudience::Open { .. } => {
            let target = super::revoke_invite::leaf_cid(&invite.chain)?.to_string();
            let invitation =
                Invitation::from_chain(&invite.chain).expect("minted invite has a subject");
            if let Err(error) = super::passlink_copy::save(&tonk, invitation, &url, &target).await {
                log!("Issued passlink has no account backup: {error}");
            }
            CreateInviteResponse::Open {
                url,
                target_cid: Some(target),
            }
        }
        InviteAudience::Scoped => CreateInviteResponse::Scoped {
            url,
            recipient_root: audience_did,
        },
    };
    Ok(Json(response))
}

/// Called only after a held passlink request has been approved. The writer's
/// operator must prove the same /use capability as the browser account.
pub(super) async fn hosted_passlink(
    tonk: &crate::TonkState,
    space: &dialog_varsig::Did,
    agent: &dialog_varsig::Did,
    remote: &Url,
) -> Result<Url, TonkWorkerError> {
    if space == agent {
        return Err(TonkWorkerError::Forbidden(
            "The agent's private space cannot be shared.".into(),
        ));
    }
    let (holder, seed) = generate_ephemeral().await?;
    let mut meta = home_address_meta(remote);
    meta.extend(tonk_invite::inviter_meta(agent));
    let repository = tonk
        .profile
        .space(space.as_ref())
        .load()
        .perform(&tonk.operator)
        .await
        .map_err(|e| TonkWorkerError::NotFound(e.to_string()))?;
    if let Some(name) =
        super::repository::repository_display_name(tonk, &repository, space.as_ref()).await
    {
        meta.extend(tonk_invite::space_name_meta(&name));
    }
    let chain: UcanDelegation = tonk
        .profile
        .access()
        .claim(Subject::from(space.clone()).attenuate(Use))
        .delegate(holder.did())
        .meta(meta)
        .perform(&tonk.operator)
        .await
        .map_err(|_| {
            TonkWorkerError::Forbidden(
                "This connection needs full space access and sharing to make a passlink.".into(),
            )
        })?;
    let invite = Invite::new(
        chain.into_chain(),
        InviteAudience::Open { seed },
        Some(remote.clone()),
    )
    .await
    .map_err(|e| TonkWorkerError::Internal(e.to_string()))?;
    let link = issue_ticket(tonk, remote, &invite.chain, seed)
        .await
        .ok_or_else(|| {
            TonkWorkerError::Conflict("The space did not accept the passlink ticket.".into())
        })?;
    record_invite(tonk, space.as_ref(), &invite, None, false).await?;
    Url::parse(&link).map_err(|error| TonkWorkerError::Internal(error.to_string()))
}

async fn record_invite(
    tonk: &crate::TonkState,
    repo_name: &str,
    invite: &Invite,
    place: Option<u64>,
    is_default: bool,
) -> Result<(), TonkWorkerError> {
    // Record the invitation on the repo's content branch: the durable
    // half of the invite. The content branch syncs across replicas, so
    // the record converges where the roster lives. The URL (with its
    // secret fragment) is never stored — only chain-derivable facts. A
    // failure here fails the mint; the claim path can self-heal a missing
    // record, but a mint that can't write its own repo's content branch
    // is broken enough to surface.
    //
    // Route through the *reactor's* cached `main` handle (keyed by the
    // routing key, the `{repo}` param) rather than a fresh
    // `repository.branch().open()`: background sync pulls/publishes through
    // the reactor's cached handle, so a commit on a separate handle leaves
    // it pinned at a stale head and the next pull's CAS fails forever.
    let invitation = Invitation::from_chain(&invite.chain)
        .expect("Invite invariant: chain has a specific subject");
    let kind = match &invite.audience {
        InviteAudience::Open { .. } => "open",
        InviteAudience::Scoped => "scoped",
    };
    let execution = InvitationExecution::new(&invitation, kind);
    // When it was minted, so a list can keep the oldest open link first.
    let minted_at = web_time::SystemTime::now()
        .duration_since(web_time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as u64)
        .unwrap_or_default();
    let minted = InvitationMinted::new(&invitation, minted_at);
    let default_link = is_default.then(|| tonk_schema::SpaceDefaultPasslink::new(&invitation));
    let listed = place.map(|place| InvitationListed::new(&invitation, place));
    let mut transaction = tonk
        .reactor
        .repository(repo_name)
        .branch(CONTENT_BRANCH)
        .transaction()
        .assert(invitation)
        .assert(execution)
        .assert(minted);
    if let Some(default_link) = default_link {
        transaction = transaction.assert(default_link);
    }
    if let Some(listed) = listed {
        transaction = transaction.assert(listed);
    }
    transaction
        .commit()
        .perform(&tonk.operator)
        .await
        .map_err(|e| TonkWorkerError::Internal(format!("failed to record invitation: {e}")))?;

    retain_invite_authority(tonk, repo_name, &invite.chain).await
}

/// Leave an open invite's `chain` in its space as the ticket of the key
/// `seed` derives, and answer the ticket link that redeems it:
/// `{origin}/space/{did}#{seed}` on the host serving the space.
///
/// `None` when the space's service did not keep the ticket — unreachable,
/// refusing, or not a service at all. The caller then hands out the
/// `access=` link, which carries the same chain and redeems the same way:
/// a share never fails because its grant could not be left in the space.
pub(super) async fn issue_ticket(
    tonk: &crate::worker::TonkState,
    access_url: &Url,
    chain: &dialog_ucan_core::DelegationChain,
    seed: [u8; 32],
) -> Option<String> {
    let subject = chain.subject()?.clone();
    if let Err(error) = tonk_account::ticket::issue(
        SiteAddress::from(dialog_remote_ucan::UcanAddress::new(access_url.as_str())),
        chain,
        &tonk.operator,
    )
    .await
    {
        log!("invite: the space did not keep the ticket; sharing the full link: {error}");
        return None;
    }
    match Ticket::new(subject, seed, access_url).and_then(|ticket| ticket.to_url()) {
        Ok(link) => Some(link),
        Err(error) => {
            log!("invite: the ticket link did not assemble; sharing the full link: {error}");
            None
        }
    }
}

/// Retain an invite's delegation chain, plus the profile-to-account union,
/// into the repository's content branch.
///
/// Retaining is what makes the invite revocable: it decomposes every
/// certificate on the chain into `dialog.ucan/*` facts and an envelope blob,
/// which is what a later [`prove`] search walks to rebuild the exact path
/// through the invite hop. A chain that is only serialized into a URL leaves
/// nothing on the branch, so revocation has nothing to find.
///
/// The union edge (`profile -> account`) rides along because the branch is a
/// shared, synced surface: without it a second device of the same account can
/// walk only as far as this device's profile key and stops, so the minting
/// device would be the only one that could ever revoke. It is subject-open,
/// so retaining it once per mint is content-addressed and free after the
/// first.
///
/// Best effort on the union half only: a profile with no account root has no
/// union to mint, and that must not fail a mint that is otherwise complete.
///
/// [`prove`]: dialog_repository::Delegations::prove
pub(super) async fn retain_invite_authority(
    tonk: &crate::TonkState,
    repo_name: &str,
    chain: &dialog_ucan_core::DelegationChain,
) -> Result<(), TonkWorkerError> {
    // The reactor's cached handle, for the same stale-head reason the
    // invitation transaction above routes through it.
    let session = tonk
        .reactor
        .repository(repo_name)
        .branch(CONTENT_BRANCH)
        .acquire(&tonk.operator)
        .await
        .map_err(|e| {
            TonkWorkerError::Internal(format!("failed to open '{repo_name}' content branch: {e}"))
        })?;

    let mut chains = vec![UcanDelegation(chain.clone())];
    match super::identity::local_root(tonk).await {
        Ok(root) => {
            let signer = tonk.profile.credential().signer().clone();
            match tonk_account::delegations::mint_account_union(&signer, &root.root_did).await {
                Ok(union) => chains.push(UcanDelegation(union)),
                Err(e) => log!("invite union edge was not minted: {e}"),
            }
        }
        Err(e) => log!("no account root on this profile, minting invite without a union: {e}"),
    }

    session
        .handle()
        .delegations()
        .retain_all(chains)
        .perform(&tonk.operator)
        .await
        .map_err(|e| {
            TonkWorkerError::Internal(format!("failed to retain the invite delegation: {e}"))
        })?;
    Ok(())
}

/// Shorten a minted invite URL via the shortcut service on the link's
/// origin: PUT the path + query, assemble `{origin}/@/{hash}` with the
/// seed fragment re-attached (the fragment never goes on the wire).
///
/// The answer is verified twice before the short link replaces the long
/// one: the returned hash must be the target's own content address
/// (`short_url` checks), and a probe `GET` of the stored shortcut must
/// actually redirect back to the target (`probe_shortcut`). A
/// content-addressed blob store passes the first — it stores the bytes
/// and answers with the same blake3 a shortener would — and only the
/// probe exposes that it serves bytes instead of a redirect. Either
/// failure means the host does not provide shortening; the caller falls
/// back to the fully functional long URL.
///
/// Shared with the `tonk:invite` command handler in [`super::repository`],
/// the other mint path, so both shorten identically.
/// How long each leg of a shortcut attempt may take.
///
/// The service answers a `PUT /@` in ~10ms, so this is a hang detector,
/// not a budget: a shortcut host that stops answering (a captive portal,
/// a stalled origin, a dropped connection) must not pin the mint on a
/// convenience. Both legs get their own timeout, so the worst case is
/// twice this — still far inside the share control's own 15s backstop
/// (`tonk_fab::logic::SHARE_TIMEOUT_MS`), which is what has to stay true
/// for the long-URL fallback to reach the clipboard.
pub(super) const SHORTCUT_TIMEOUT_MS: u32 = tonk_invite::shortcut::TIMEOUT_MS;

pub(super) async fn shorten(url: &str) -> Result<String, TonkWorkerError> {
    let request = ShortcutRequest::new(url)
        .map_err(|e| TonkWorkerError::Internal(format!("failed to derive shortcut: {e}")))?;
    let hash = put_shortcut(request.endpoint.as_str(), request.target.clone()).await?;
    let short = request
        .short_url(&hash)
        .map_err(|e| TonkWorkerError::Internal(format!("failed to assemble short URL: {e}")))?;
    probe_shortcut(&request, &hash).await?;
    Ok(short)
}

/// `AbortSignal.timeout(SHORTCUT_TIMEOUT_MS)`, or `None` on a runtime
/// without it.
///
/// `web-sys` generates this static as a NON-catching binding, so calling
/// it where `AbortSignal.timeout` is absent throws straight through the
/// wasm frame instead of returning an error — killing the mint that the
/// timeout exists to protect, which is precisely the failure the whole
/// best-effort shortcut is written to avoid. Feature-detect instead: no
/// signal means an untimed request, exactly what it was before the
/// timeout existed, and the share control's own backstop still ends the
/// wait. Never a thrown mint.
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
fn shortcut_timeout_signal() -> Option<web_sys::AbortSignal> {
    use wasm_bindgen::JsValue;

    let constructor =
        js_sys::Reflect::get(&js_sys::global(), &JsValue::from_str("AbortSignal")).ok()?;
    let timeout = js_sys::Reflect::get(&constructor, &JsValue::from_str("timeout")).ok()?;
    timeout
        .is_function()
        .then(|| web_sys::AbortSignal::timeout_with_u32(SHORTCUT_TIMEOUT_MS))
}

/// Probe the stored shortcut: `HEAD {origin}/@/{hash}` must redirect
/// back to the stored target. HEAD, not GET — the landing URL is the
/// whole answer, so there is no reason to download the app shell behind
/// it (the same choice `<tonk-invite-link>` documents). The browser
/// fetch follows the redirect; `redirected` plus the landing URL is the
/// proof.
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
async fn probe_shortcut(request: &ShortcutRequest, hash: &str) -> Result<(), TonkWorkerError> {
    use wasm_bindgen::JsCast;
    use wasm_bindgen_futures::JsFuture;
    use web_sys::{Request, RequestInit, Response};

    let probe = request
        .probe_url(hash)
        .map_err(|e| TonkWorkerError::Internal(format!("shortcut probe URL: {e}")))?;
    let init = RequestInit::new();
    init.set_method("HEAD");
    init.set_signal(shortcut_timeout_signal().as_ref());
    let probe_request = Request::new_with_str_and_init(&probe, &init)
        .map_err(|e| TonkWorkerError::Internal(format!("shortcut probe request: {e:?}")))?;
    let global: web_sys::ServiceWorkerGlobalScope = js_sys::global()
        .dyn_into()
        .map_err(|_| TonkWorkerError::Internal("not in a service-worker scope".to_owned()))?;
    let response: Response = JsFuture::from(global.fetch_with_request(&probe_request))
        .await
        .and_then(|v| v.dyn_into())
        .map_err(|e| TonkWorkerError::Internal(format!("shortcut probe HEAD: {e:?}")))?;
    if !response.redirected() {
        return Err(TonkWorkerError::Internal(format!(
            "the shortcut host answered the probe without redirecting (HTTP {})",
            response.status()
        )));
    }
    request
        .verify_resolved(&response.url())
        .map_err(|e| TonkWorkerError::Internal(format!("shortcut probe: {e}")))
}

/// Probe the stored shortcut without following the redirect: a
/// conforming service answers 3xx with a `Location` that resolves back
/// to the stored target. HEAD — the landing URL is the whole answer.
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
async fn probe_shortcut(request: &ShortcutRequest, hash: &str) -> Result<(), TonkWorkerError> {
    let probe = request
        .probe_url(hash)
        .map_err(|e| TonkWorkerError::Internal(format!("shortcut probe URL: {e}")))?;
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(std::time::Duration::from_millis(SHORTCUT_TIMEOUT_MS.into()))
        .build()
        .map_err(|e| TonkWorkerError::Internal(format!("shortcut probe client: {e}")))?;
    let response = client
        .head(&probe)
        .send()
        .await
        .map_err(|e| TonkWorkerError::Internal(format!("shortcut probe HEAD: {e}")))?;
    if !response.status().is_redirection() {
        return Err(TonkWorkerError::Internal(format!(
            "the shortcut host answered the probe without redirecting (HTTP {})",
            response.status()
        )));
    }
    let location = response
        .headers()
        .get(reqwest::header::LOCATION)
        .and_then(|value| value.to_str().ok())
        .ok_or_else(|| {
            TonkWorkerError::Internal("the shortcut probe redirect carries no Location".to_owned())
        })?;
    let resolved = tonk_invite::shortcut::resolve_location(&probe, location)
        .map_err(|e| TonkWorkerError::Internal(format!("shortcut probe: {e}")))?;
    request
        .verify_resolved(&resolved)
        .map_err(|e| TonkWorkerError::Internal(format!("shortcut probe: {e}")))
}

/// PUT a shortcut target, returning the hash the service responds with.
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
async fn put_shortcut(endpoint: &str, target: String) -> Result<String, TonkWorkerError> {
    use wasm_bindgen::JsCast;
    use wasm_bindgen_futures::JsFuture;
    use web_sys::{Request, RequestInit, Response};

    let init = RequestInit::new();
    init.set_method("PUT");
    init.set_body(&target.into());
    init.set_signal(shortcut_timeout_signal().as_ref());
    let request = Request::new_with_str_and_init(endpoint, &init)
        .map_err(|e| TonkWorkerError::Internal(format!("shortcut request: {e:?}")))?;

    let global: web_sys::ServiceWorkerGlobalScope = js_sys::global()
        .dyn_into()
        .map_err(|_| TonkWorkerError::Internal("not in a service-worker scope".to_owned()))?;
    let response: Response = JsFuture::from(global.fetch_with_request(&request))
        .await
        .and_then(|v| v.dyn_into())
        .map_err(|e| TonkWorkerError::Internal(format!("shortcut PUT: {e:?}")))?;
    if !response.ok() {
        return Err(TonkWorkerError::Internal(format!(
            "shortcut PUT returned HTTP {}",
            response.status()
        )));
    }
    let text = JsFuture::from(
        response
            .text()
            .map_err(|e| TonkWorkerError::Internal(format!("shortcut response: {e:?}")))?,
    )
    .await
    .map_err(|e| TonkWorkerError::Internal(format!("shortcut response: {e:?}")))?;
    text.as_string()
        .ok_or_else(|| TonkWorkerError::Internal("shortcut response is not a string".to_owned()))
}

/// PUT a shortcut target, returning the hash the service responds with.
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
async fn put_shortcut(endpoint: &str, target: String) -> Result<String, TonkWorkerError> {
    let response = reqwest::Client::builder()
        .timeout(std::time::Duration::from_millis(SHORTCUT_TIMEOUT_MS.into()))
        .build()
        .map_err(|e| TonkWorkerError::Internal(format!("shortcut PUT client: {e}")))?
        .put(endpoint)
        .body(target)
        .send()
        .await
        .map_err(|e| TonkWorkerError::Internal(format!("shortcut PUT: {e}")))?;
    if !response.status().is_success() {
        let status = response.status();
        let detail = response.text().await.unwrap_or_default();
        return Err(TonkWorkerError::Internal(format!(
            "shortcut PUT returned HTTP {status}: {detail}"
        )));
    }
    response
        .text()
        .await
        .map_err(|e| TonkWorkerError::Internal(format!("shortcut response: {e}")))
}

/// Why a space cannot produce a shareable invite.
///
/// Both variants mean an invite that would fail its recipient: one that
/// can never sync. [`Self::UnshareableRemote`] is terminal;
/// [`Self::NotSynced`] names something the share prompt can attach, so it
/// offers it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RemoteRefusal {
    /// `main` has no upstream at all, and the account has a provider to
    /// attach one to. Repairable by attaching a remote.
    NotSynced,
    /// No upstream, and nobody has registered: the account this device
    /// has held since first boot is not a customer of any provider.
    /// Repairable by registering, which is what the bar offers.
    NeedsAccount,
    /// No upstream, and the account enrolled but never confirmed the
    /// emailed link. Repairable in the user's inbox, not in the bar —
    /// attaching now would wire a remote the service refuses.
    NeedsActivation,
    /// No upstream, and the account's service was withdrawn. Terminal.
    Suspended,
    /// `main` tracks something that is not a remote, or a remote whose site
    /// address is not a UCAN endpoint. An invite URL has no way to express
    /// either, so there is nothing to offer.
    UnshareableRemote,
}

impl RemoteRefusal {
    /// The stable class string carried on `xyz.tonk.share/blocked`. Wire
    /// vocabulary the bar branches on, so it comes from `tonk-worker-api`
    /// rather than a literal here that agrees with the bar's by luck.
    pub(crate) fn code(self) -> &'static str {
        use tonk_worker_api::share;
        match self {
            Self::NotSynced => share::BLOCKED_NOT_SYNCED,
            Self::NeedsAccount => share::BLOCKED_NEEDS_ACCOUNT,
            Self::NeedsActivation => share::BLOCKED_NEEDS_ACTIVATION,
            Self::Suspended => share::BLOCKED_SUSPENDED,
            Self::UnshareableRemote => share::BLOCKED_UNSHAREABLE_REMOTE,
        }
    }

    /// The sentence shown to the user.
    pub(crate) fn detail(self) -> &'static str {
        match self {
            Self::NotSynced => "This space only exists on this device.",
            Self::NeedsAccount => {
                "Sharing needs an account, so the people you share with have somewhere to sync from."
            }
            Self::NeedsActivation => "Check your email and confirm your address, then share again.",
            Self::Suspended => "This account's sync service has been suspended.",
            Self::UnshareableRemote => "This space's sync server can't be shared.",
        }
    }
}

/// Say WHY a space has no upstream, given what this profile's account has
/// registered.
///
/// `resolve_remote_url` sees only the repository, so every unsynced space
/// reads as [`RemoteRefusal::NotSynced`] — "attach a remote". That is
/// the right answer only when there is a provider to attach to. A device
/// has an account from first boot, so the interesting cases are the ones
/// before registration finishes, and each wants a different remedy:
/// register, go confirm an email, or nothing at all.
///
/// Only `NotSynced` is refined. Every other refusal already knows its
/// own cause.
pub(crate) async fn explain_refusal(
    tonk: &crate::worker::TonkState,
    refusal: RemoteRefusal,
) -> RemoteRefusal {
    use crate::router::customer::{Registration, registration};

    if !matches!(refusal, RemoteRefusal::NotSynced) {
        return refusal;
    }
    match registration(tonk).await {
        Registration::Served { .. } => RemoteRefusal::NotSynced,
        Registration::AwaitingActivation { .. } => RemoteRefusal::NeedsActivation,
        Registration::Suspended => RemoteRefusal::Suspended,
        Registration::Unregistered => RemoteRefusal::NeedsAccount,
    }
}

/// Explicit operational endpoints attached to one invite-ready remote.
#[derive(Debug, Clone)]
pub(crate) struct RemoteExecutionUrls {
    /// UCAN access-service endpoint advertised in the invite.
    pub(crate) access_url: Url,
}

/// Operational endpoints attached to the actual configured sync upstream.
#[derive(Debug, Clone)]
pub(crate) struct ConfiguredRemoteExecutionUrls {
    /// UCAN access-service endpoint used by synchronization.
    pub(crate) access_url: Url,
}

/// The outcome of probing a repository for a configured UCAN sync endpoint.
#[derive(Debug, Clone)]
pub(crate) enum ConfiguredRemoteRequirement {
    /// A UCAN endpoint suitable for synchronization and backup.
    Ready(ConfiguredRemoteExecutionUrls),
    /// No usable configured upstream. See [`RemoteRefusal`].
    Refused(RemoteRefusal),
}

/// The outcome of probing a repository for an invite-ready sync endpoint.
#[derive(Debug, Clone)]
pub(crate) enum RemoteRequirement {
    /// A UCAN endpoint an invite can advertise.
    Ready(RemoteExecutionUrls),
    /// No such endpoint. See [`RemoteRefusal`].
    Refused(RemoteRefusal),
}

pub(crate) async fn resolve_configured_remote_url_with<R>(
    repository: &dialog_repository::Repository<R>,
    operator: &crate::worker::DefaultOperator,
) -> Result<ConfiguredRemoteRequirement, TonkWorkerError>
where
    R: Principal + Clone,
{
    let main = repository
        .branch("main")
        .open()
        .perform(operator)
        .await
        .map_err(|e| {
            TonkWorkerError::Internal(format!(
                "failed to probe branch 'main' while resolving remote URL: {e}"
            ))
        })?;

    let remote = match tonk_account::peer::upstream(&main) {
        Some(Upstream::Remote { remote, .. }) => remote,
        None => {
            return Ok(ConfiguredRemoteRequirement::Refused(
                RemoteRefusal::NotSynced,
            ));
        }
        Some(_) => {
            return Ok(ConfiguredRemoteRequirement::Refused(
                RemoteRefusal::UnshareableRemote,
            ));
        }
    };
    let remote_name = remote.name();

    let access_url = match remote.address().site() {
        SiteAddress::Ucan(ucan) => Url::parse(ucan.endpoint()).map_err(|e| {
            TonkWorkerError::Internal(format!(
                "remote '{remote_name}' has unparseable UCAN endpoint '{}': {e}",
                ucan.endpoint()
            ))
        })?,
        _ => {
            return Ok(ConfiguredRemoteRequirement::Refused(
                RemoteRefusal::UnshareableRemote,
            ));
        }
    };

    Ok(ConfiguredRemoteRequirement::Ready(
        ConfiguredRemoteExecutionUrls { access_url },
    ))
}

/// Probe `main` for an invite-ready endpoint.
pub(crate) async fn resolve_remote_url<'a, R>(
    tonk: &'a crate::worker::TonkState,
    repository: &'a dialog_repository::Repository<R>,
) -> Result<RemoteRequirement, TonkWorkerError>
where
    R: Principal + Clone,
{
    resolve_remote_url_with(repository, &tonk.operator).await
}

/// [`resolve_remote_url`] against a bare operator rather than the whole
/// [`TonkState`] — for callers that must not hold state across this await.
pub(crate) async fn resolve_remote_url_with<R>(
    repository: &dialog_repository::Repository<R>,
    operator: &crate::worker::DefaultOperator,
) -> Result<RemoteRequirement, TonkWorkerError>
where
    R: Principal + Clone,
{
    match resolve_configured_remote_url_with(repository, operator).await? {
        ConfiguredRemoteRequirement::Refused(reason) => Ok(RemoteRequirement::Refused(reason)),
        ConfiguredRemoteRequirement::Ready(remote) => {
            Ok(RemoteRequirement::Ready(RemoteExecutionUrls {
                access_url: remote.access_url,
            }))
        }
    }
}

#[cfg(test)]
mod refusal_copy_tests {
    use super::RemoteRefusal;

    #[test]
    fn it_uses_space_in_user_facing_refusals() {
        for detail in [
            RemoteRefusal::NotSynced.detail(),
            RemoteRefusal::NeedsAccount.detail(),
            RemoteRefusal::NeedsActivation.detail(),
            RemoteRefusal::Suspended.detail(),
            RemoteRefusal::UnshareableRemote.detail(),
        ] {
            assert!(!detail.to_ascii_lowercase().contains("spot"), "{detail}");
        }
        assert_eq!(
            RemoteRefusal::NotSynced.detail(),
            "This space only exists on this device."
        );
        assert_eq!(
            RemoteRefusal::UnshareableRemote.detail(),
            "This space's sync server can't be shared."
        );
    }
}

#[cfg(all(test, target_arch = "wasm32", target_os = "unknown"))]
mod tests {
    use wasm_bindgen_test::wasm_bindgen_test_configure;
    wasm_bindgen_test_configure!(run_in_service_worker);

    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use dialog_repository::RepositoryExt as _;
    use tower::ServiceExt;

    use tonk_invite::Invite;
    use tonk_schema::Invitation;
    use tonk_schema::prelude::DidExt as _;

    use crate::axum::RequestOrigin;
    use crate::router::tests::{attach_remote, content_invitations, put_repo, test_state};
    use crate::router::{CreateInviteResponse, api_router_with_state};

    #[dialog_common::test]
    async fn agent_handoff_rejects_a_changed_account_generation_before_minting() {
        let (app, state, _lsp) = api_router_with_state(test_state().await);
        let key = put_repo(&app, "handoff-generation").await;
        attach_remote(&app, &key, "https://sync.example.test/ucan/").await;
        let mut previous = crate::router::identity::local_root(&*state.read().await)
            .await
            .unwrap();
        // Same root, different captured attachment: root equality alone is
        // insufficient to let an earlier operation publish a handoff.
        previous.bytes.push(0);
        let result = super::mint_invite(
            state.clone(),
            key.clone(),
            RequestOrigin::parse("https://local.example/").unwrap(),
            super::CreateInviteRequest {
                recipient_root: Some(previous.root_did.clone()),
                ..Default::default()
            },
            Some(&previous),
            None,
        )
        .await;
        assert!(matches!(result, Err(crate::TonkWorkerError::Conflict(_))));
        assert!(content_invitations(&state, &key).await.is_empty());
        crate::router::account::detach_test_account(&*state.read().await)
            .await
            .unwrap();
        let result = super::create_agent_handoff(
            state.clone(),
            key.clone(),
            RequestOrigin::parse("https://local.example/").unwrap(),
        )
        .await;
        assert!(
            result.is_err(),
            "signed-out browser must not mint a handoff"
        );
        assert!(content_invitations(&state, &key).await.is_empty());
    }

    /// Minting an invite records an `Invitation` on the repo's content
    /// branch whose entity matches what a claimer derives from the
    /// URL, and whose inviter is the minting profile.
    #[dialog_common::test]
    async fn it_records_the_invitation_on_mint() {
        let (app, state, _lsp) = api_router_with_state(test_state().await);

        // Create the repo; address it by the minted routing key. The
        // route now refuses a local-only repo, so give it a remote first.
        let key = put_repo(&app, "test-mint-invitation").await;
        attach_remote(&app, &key, "https://sync.example.test/ucan/").await;

        // Mint an open invite.
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(format!("/api/repository/{key}/invite"))
                    .method("POST")
                    .header("content-type", "application/json")
                    .extension(
                        RequestOrigin::parse("https://local.example/invite").expect("valid origin"),
                    )
                    .body(Body::from("{}"))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let minted: CreateInviteResponse = serde_json::from_slice(&bytes).unwrap();
        assert!(minted.url().query_pairs().any(|(name, value)| {
            name == tonk_analytics::launch::CHANNEL_PARAMETER && value == "reshare"
        }));
        assert!(minted.url().query_pairs().any(|(name, value)| {
            name == tonk_analytics::launch::SPACE_PARAMETER
                && value == tonk_analytics::anonymize(&key)
        }));

        // The claimer-side derivation from the URL matches the record.
        let parsed = Invite::parse_url(minted.url().as_str()).await.unwrap();
        let expected = Invitation::from_chain(&parsed.chain).unwrap();

        // The minted leaf names the space's upstream in its signed meta,
        // so the endpoint survives without the `remote=` parameter.
        let embedded = tonk_invite::home_address(&parsed.chain).unwrap();
        assert_eq!(
            embedded.map(String::from),
            Some("https://sync.example.test/ucan/".to_owned())
        );

        let invitations = content_invitations(&state, &key).await;
        assert_eq!(invitations.len(), 1, "exactly the minted invitation");
        assert_eq!(invitations[0].this, expected.this);

        let root_entity = {
            let guard = state.read().await;
            crate::router::identity::root_did(&guard)
                .await
                .expect("test profile has a root")
                .this()
        };
        assert_eq!(invitations[0].inviter.0, root_entity);

        // The listing names that same entity, the one a claim records
        // as how its member got in, so a client can say who used a link.
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(format!("/api/repository/{key}/invites"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let listed: Vec<tonk_worker_api::InvitationSummary> =
            serde_json::from_slice(&bytes).unwrap();
        assert_eq!(listed.len(), 1, "the minted invitation is listed");
        assert_eq!(listed[0].invitation, expected.this.to_string());
        let CreateInviteResponse::Open { target_cid, .. } = minted else {
            panic!("expected an open invitation");
        };
        assert_eq!(target_cid.as_ref(), Some(&listed[0].target_cid));
        assert!(
            listed[0].minted_at.is_some(),
            "a fresh invitation lists when it was minted"
        );
    }

    /// A link minted to replace the default lists in its place, ahead of
    /// a link made before it, so a reset default stays the default.
    #[dialog_common::test]
    async fn it_lists_a_replacing_link_in_the_place_of_the_one_it_replaces() {
        let (app, _state, _lsp) = api_router_with_state(test_state().await);
        let key = put_repo(&app, "test-replace-invitation").await;
        attach_remote(&app, &key, "https://sync.example.test/ucan/").await;

        let call = |method: &'static str, path: String, body: String| {
            let app = app.clone();
            async move {
                let response = app
                    .oneshot(
                        Request::builder()
                            .uri(path)
                            .method(method)
                            .header("content-type", "application/json")
                            .extension(
                                RequestOrigin::parse("https://local.example/invite")
                                    .expect("valid origin"),
                            )
                            .body(if body.is_empty() {
                                Body::empty()
                            } else {
                                Body::from(body)
                            })
                            .unwrap(),
                    )
                    .await
                    .unwrap();
                let status = response.status();
                let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
                    .await
                    .unwrap();
                (status, bytes)
            }
        };
        let rows = || async {
            let (status, bytes) = call(
                "GET",
                format!("/api/repository/{key}/invites"),
                String::new(),
            )
            .await;
            assert_eq!(status, StatusCode::OK);
            serde_json::from_slice::<Vec<tonk_worker_api::InvitationSummary>>(&bytes).unwrap()
        };
        let invite = format!("/api/repository/{key}/invite");

        let (status, _) = call(
            "POST",
            invite.clone(),
            serde_json::json!({"isDefault":true}).to_string(),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let first = rows().await;
        assert_eq!(first.len(), 1);
        let default = first[0].clone();
        assert!(default.is_default);
        let (status, _) = call("POST", invite.clone(), "{}".into()).await;
        assert_eq!(status, StatusCode::OK);
        let before = rows().await;
        assert_eq!(
            before[0].target_cid, default.target_cid,
            "the older link lists first"
        );
        let second = before[1].target_cid.clone();

        // Reset mints the replacement first; revoking the old one is the
        // service's (not reachable here), and the order already holds.
        let (status, _) = call(
            "POST",
            invite.clone(),
            serde_json::json!({ "replaces": default.target_cid }).to_string(),
        )
        .await;
        assert_eq!(status, StatusCode::OK);

        let listed = rows().await;
        assert_eq!(listed.len(), 3);
        assert_eq!(listed.iter().filter(|row| row.is_default).count(), 1);
        let replacing = listed
            .iter()
            .position(|row| row.target_cid != default.target_cid && row.target_cid != second)
            .expect("the replacing link is listed");
        assert!(listed[replacing].is_default);
        assert_eq!(
            listed[replacing].listed_at, default.minted_at,
            "the replacing link takes the default's place"
        );
        assert!(
            replacing
                < listed
                    .iter()
                    .position(|row| row.target_cid == second)
                    .unwrap(),
            "the replacing link lists ahead of the link made before it"
        );

        // Verify the signed link itself and the management projection together.
        let expires = super::Timestamp::now().to_unix() + 86400;
        for (role, command) in [("read", "/use/get"), ("write", "/use"), ("admin", "/")] {
            let (status, bytes) = call(
                "POST",
                invite.clone(),
                serde_json::json!({ "role": role, "expiresAt": expires }).to_string(),
            )
            .await;
            assert_eq!(status, StatusCode::OK);
            let minted: CreateInviteResponse = serde_json::from_slice(&bytes).unwrap();
            let parsed = Invite::parse_url(minted.url().as_str()).await.unwrap();
            assert_eq!(parsed.chain.ability(), command);
            assert_eq!(parsed.chain.expiration().unwrap().to_unix(), expires);
            let CreateInviteResponse::Open { target_cid, .. } = minted else {
                panic!("expected open invite")
            };
            let listed = rows().await;
            let row = listed
                .iter()
                .find(|r| Some(&r.target_cid) == target_cid.as_ref())
                .unwrap();
            assert_eq!(serde_json::to_value(row.role).unwrap(), role);
            assert_eq!(row.expires_at, Some(expires));
        }

        // Replacing a link this space doesn't list is refused.
        let (status, _) = call(
            "POST",
            invite,
            serde_json::json!({ "replaces": "bafy-not-a-link" }).to_string(),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }

    /// A space created without a remote refuses, and says which case it was.
    #[dialog_common::test]
    async fn it_refuses_a_repository_with_no_upstream() {
        use crate::router::create_invite::{RemoteRefusal, RemoteRequirement, resolve_remote_url};

        let (app, state, _lsp) = api_router_with_state(test_state().await);
        let key = put_repo(&app, "test-no-upstream").await;

        let tonk = state.read().await;
        let repository = tonk
            .profile
            .space(&key)
            .load()
            .perform(&tonk.operator)
            .await
            .expect("repository loads");

        let requirement = resolve_remote_url(&tonk, &repository)
            .await
            .expect("probe succeeds");

        assert!(matches!(
            requirement,
            RemoteRequirement::Refused(RemoteRefusal::NotSynced)
        ));
    }

    #[dialog_common::test]
    async fn it_names_the_refusal_classes() {
        use crate::router::create_invite::RemoteRefusal;

        assert_eq!(RemoteRefusal::NotSynced.code(), "not-synced");
        assert_eq!(
            RemoteRefusal::UnshareableRemote.code(),
            "unshareable-remote"
        );
        assert_eq!(
            RemoteRefusal::NotSynced.detail(),
            "This space only exists on this device."
        );
        assert_eq!(
            RemoteRefusal::UnshareableRemote.detail(),
            "This space's sync server can't be shared."
        );
    }

    /// The HTTP mint route refuses a local-only repository rather than
    /// answering with an invite that can never sync.
    #[dialog_common::test]
    async fn it_rejects_a_mint_for_a_local_only_repository() {
        let (app, _state, _lsp) = api_router_with_state(test_state().await);
        let key = put_repo(&app, "test-http-local-only").await;

        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/api/repository/{key}/invite"))
                    .extension(
                        RequestOrigin::parse("https://local.example/invite").expect("valid origin"),
                    )
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::CONFLICT);
    }

    /// The HTTP route is a second boundary behind the FABB account check: a
    /// stale client must not be able to mint from an unattached profile.
    #[dialog_common::test]
    async fn it_rejects_a_mint_without_an_account() {
        let (app, state, _lsp) = api_router_with_state(test_state().await);
        let key = put_repo(&app, "test-http-account-required").await;
        attach_remote(&app, &key, "https://sync.example.test/ucan/").await;
        {
            let tonk = state.read().await;
            crate::router::account::detach_test_account(&tonk)
                .await
                .expect("the test account detaches");
        }

        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/api/repository/{key}/invite"))
                    .extension(
                        RequestOrigin::parse("https://local.example/invite").expect("valid origin"),
                    )
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        assert!(
            content_invitations(&state, &key).await.is_empty(),
            "a provider-free profile records no invitation"
        );
    }

    #[dialog_common::test]
    async fn it_uses_the_request_origin_and_rejects_unknown_fields() {
        let (app, _state, _lsp) = api_router_with_state(test_state().await);
        let key = put_repo(&app, "test-request-origin").await;
        attach_remote(&app, &key, "https://sync.example.test/ucan/").await;

        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/api/repository/{key}/invite"))
                    .header("content-type", "application/json")
                    .extension(
                        RequestOrigin::parse(
                            "https://staging.example.test/source?ignored=yes#ignored",
                        )
                        .expect("valid origin"),
                    )
                    .body(Body::from("{}"))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let minted: CreateInviteResponse = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(
            minted.url().origin().ascii_serialization(),
            "https://staging.example.test"
        );
        assert_eq!(minted.url().path(), "/join");

        let response = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/api/repository/{key}/invite"))
                    .header("content-type", "application/json")
                    .extension(
                        RequestOrigin::parse("https://local.example/invite").expect("valid origin"),
                    )
                    .body(Body::from(r#"{"baseURL":"https://wrong.example/join"}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    }
}
