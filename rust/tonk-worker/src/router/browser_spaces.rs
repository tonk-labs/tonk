//! Spaces kept by the signed-out workspace this browser just left.
use crate::TonkWorkerError;
use crate::worker::TonkState;
use dialog_varsig::Did;
use serde::{Deserialize, Serialize};
use tonk_schema::prelude::DidExt as _;

#[derive(Serialize, Deserialize)]
struct Offer {
    account: Did,
    branch: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BrowserSpace {
    pub subject: Did,
    pub name: String,
}

fn offer_site(tonk: &TonkState) -> String {
    crate::credential::branch_site("tonk-browser-spaces-v1", &tonk.active_branch)
}

pub(super) async fn remember(
    tonk: &TonkState,
    account: &Did,
    branch: &str,
) -> Result<(), TonkWorkerError> {
    let bytes = serde_json::to_vec(&Offer {
        account: account.clone(),
        branch: branch.into(),
    })
    .map_err(super::agent_connections::failure)?;
    tonk.profile
        .secrets()
        .site(offer_site(tonk))
        .save(bytes)
        .perform(&tonk.profile)
        .await
        .map_err(super::agent_connections::failure)
}

async fn offer(tonk: &TonkState) -> Result<Option<Offer>, TonkWorkerError> {
    let bytes = match tonk
        .profile
        .secrets()
        .site(offer_site(tonk))
        .load::<Vec<u8>>()
        .perform(&tonk.profile)
        .await
    {
        Ok(value) => value,
        Err(error) if crate::credential::is_missing(&error) => return Ok(None),
        Err(error) => return Err(super::agent_connections::failure(error)),
    };
    let offer: Offer = serde_json::from_slice(&bytes).map_err(super::agent_connections::failure)?;
    let root = super::identity::load_record(tonk).await?;
    if root.is_none()
        || offer.branch == tonk.active_branch
        || super::identity::local_root(tonk).await?.root_did != offer.account
    {
        return Ok(None);
    }
    Ok(Some(offer))
}

pub(super) async fn on_branch(
    tonk: &TonkState,
    branch: &str,
) -> Result<Vec<BrowserSpace>, TonkWorkerError> {
    let session = tonk
        .reactor
        .profile_repository()
        .branch(branch)
        .acquire(&tonk.operator)
        .await
        .map_err(super::agent_connections::failure)?;
    let spaces = tonk_schema::directory::spaces(session.handle(), &tonk.operator)
        .await
        .map_err(super::agent_connections::failure)?;
    Ok(spaces
        .into_iter()
        .map(|row| BrowserSpace {
            name: row.name.unwrap_or_else(|| row.subject.to_string()),
            subject: row.subject,
        })
        .collect())
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BrowserOffer {
    pub account: Did,
    pub spaces: Vec<BrowserSpace>,
}

pub(super) async fn listed(tonk: &TonkState) -> Result<Option<BrowserOffer>, TonkWorkerError> {
    let Some(offer) = offer(tonk).await? else {
        return Ok(None);
    };
    let spaces = on_branch(tonk, &offer.branch).await?;
    Ok((!spaces.is_empty()).then_some(BrowserOffer {
        account: offer.account,
        spaces,
    }))
}

#[dialog_capability::provider]
impl dialog_capability::Provider<tonk_schema::command::AdoptBrowserSpace> for super::CommandEnv {
    async fn execute(
        &self,
        command: tonk_schema::command::AdoptBrowserSpace,
    ) -> tonk_schema::invocation::Outcome {
        use tonk_schema::invocation::{Done, Failure};
        let subject: Did = command.space.0.to_string().parse().map_err(Failure::new)?;
        let transition = self.state().read().await.profile_transition.clone();
        let _guard = transition.lock().await;
        let tonk = self.state().read().await;
        if !self.from_profile() || self.origin().branch != tonk.active_branch {
            return Err(Failure::new("Reopen the hub for the active account."));
        }
        let offer = offer(&tonk)
            .await
            .map_err(Failure::new)?
            .ok_or_else(|| Failure::new("There are no browser spaces to add."))?;
        if command.account.0 != offer.account.this() {
            return Err(Failure::new("The signed-in account changed."));
        }
        if !on_branch(&tonk, &offer.branch)
            .await
            .map_err(Failure::new)?
            .iter()
            .any(|row| row.subject == subject)
        {
            return Err(Failure::new(
                "The space is no longer offered by this browser.",
            ));
        }
        super::rotation::carry_selected(&tonk, &offer.branch, &subject)
            .await
            .map_err(Failure::new)?;
        #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
        super::adopt::reconcile_account_spaces(&tonk).await;
        Done::with(subject.this())
    }
}
