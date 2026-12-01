//! Store only the encrypted copy in the issuer's synchronized account profile.
use super::{AppState, account_state, identity};
use crate::{TonkState, TonkWorkerError};
use axum::{
    Json,
    extract::{Path, State},
    http::header,
};
use dialog_query::{Output as _, Query, Term};
use dialog_repository::RepositoryExt as _;
use dialog_varsig::Did;
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
use tokio::sync::oneshot;
use tonk_handler_macros::wasm_compat;
use tonk_identity::{passlink::PasslinkBackup, sealed::RecipientKey};
use tonk_schema::{Invitation, invitation::PasslinkCopy, prelude::DidExt as _};
use tonk_worker_api::InvitationKind;
use url::Url;

fn failure(error: impl std::fmt::Display) -> TonkWorkerError {
    TonkWorkerError::Internal(format!("account passlink backup: {error}"))
}

pub(super) async fn records(
    tonk: &TonkState,
    space: &Did,
) -> Result<Vec<PasslinkCopy>, TonkWorkerError> {
    let branch = tonk
        .reactor
        .profile_repository()
        .branch(&tonk.active_branch)
        .acquire(&tonk.operator)
        .await
        .map_err(failure)?;
    branch
        .handle()
        .query()
        .select(Query::<PasslinkCopy> {
            this: Term::var("this"),
            subject: Term::from(space.this()),
            backup: Term::var("backup"),
        })
        .perform(&tonk.operator)
        .try_vec()
        .await
        .map_err(failure)
}

pub(super) async fn save(
    tonk: &TonkState,
    invitation: Invitation,
    url: &Url,
    target: &str,
) -> Result<(), TonkWorkerError> {
    let ready = account_state::require_ready_account_state(tonk).await?;
    let root = identity::local_root(tonk).await?;
    let recipient = match root.encryption_key {
        Some(key) => key,
        None => account_state::read_sealed_inbox(tonk, &ready)
            .await?
            .ok_or_else(|| failure("account has no published encryption key"))?,
    };
    let space = invitation.subject.0.to_string().parse().map_err(failure)?;
    let backup = PasslinkBackup::seal(
        url.clone(),
        &ready.subject,
        &space,
        target,
        RecipientKey::try_from(&recipient)
            .map_err(failure)?
            .secret(),
    )
    .map_err(failure)?;
    let copy = PasslinkCopy {
        this: invitation.this,
        subject: invitation.subject,
        backup: tonk_schema::domain::invitation::Backup(
            serde_json::to_vec(&backup).map_err(failure)?,
        ),
    };
    tonk.reactor
        .profile_repository()
        .branch(&tonk.active_branch)
        .transaction()
        .assert(copy)
        .commit()
        .perform(&tonk.operator)
        .await
        .map_err(failure)?;
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    tonk.sync_queue.mark_dirty(&ready.key, js_sys::Date::now());
    Ok(())
}

#[wasm_compat]
pub async fn read(
    State(state): State<AppState>,
    Path((repo, target)): Path<(String, String)>,
) -> Result<
    (
        [(header::HeaderName, &'static str); 1],
        Json<serde_json::Value>,
    ),
    TonkWorkerError,
> {
    let missing = || TonkWorkerError::NotFound("No active saved passlink for this account".into());
    let Json(rows) = super::revoke_invite::list(State(state.clone()), Path(repo.clone())).await?;
    let now = web_time::SystemTime::now()
        .duration_since(web_time::UNIX_EPOCH)
        .map_err(failure)?
        .as_secs();
    let row = rows
        .into_iter()
        .find(|row| {
            row.target_cid == target
                && row.kind == InvitationKind::Open
                && row.status == "active"
                && row.expires_at.is_none_or(|end| end as u64 > now)
        })
        .ok_or_else(missing)?;
    let tonk = state.read().await.clone();
    let root = identity::local_root(&tonk).await?;
    let space = tonk
        .profile
        .space(&repo)
        .load()
        .perform(&tonk.operator)
        .await
        .map_err(failure)?
        .did();
    let copy = records(&tonk, &space)
        .await?
        .into_iter()
        .find(|copy| copy.this.to_string() == row.invitation)
        .ok_or_else(missing)?;
    let backup: PasslinkBackup = serde_json::from_slice(&copy.backup.0).map_err(failure)?;
    let endpoint =
        super::customer::ucan_endpoint(&super::customer::home_service_origin(&tonk).await?)?;
    Ok((
        [(header::CACHE_CONTROL, "no-store")],
        Json(
            serde_json::json!({"account":root.root_did,"space":space,"target":target,"endpoint":endpoint,"credentialId": (!root.credential_id.is_empty()).then_some(root.credential_id),"backup":backup}),
        ),
    ))
}
