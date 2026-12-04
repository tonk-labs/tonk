//! Spaces kept by the signed-out workspace this browser just left.
use crate::TonkWorkerError;
use crate::worker::TonkState;
use dialog_varsig::Did;
use serde::{Deserialize, Serialize};
use tonk_schema::prelude::DidExt as _;

#[derive(Serialize, Deserialize)]
struct Offer {
    account: Did,
    branches: Vec<String>,
    #[serde(default)]
    deferred: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BrowserSpace {
    pub subject: Did,
    pub name: String,
    pub synced: bool,
}

fn offer_site(tonk: &TonkState) -> String {
    crate::credential::branch_site("tonk-browser-spaces-v1", &tonk.active_branch)
}

pub(super) async fn remember(
    tonk: &TonkState,
    account: &Did,
    branch: Option<&str>,
) -> Result<(), TonkWorkerError> {
    let mut offer = stored(tonk)
        .await?
        .filter(|offer| &offer.account == account)
        .unwrap_or_else(|| Offer {
            account: account.clone(),
            branches: Vec::new(),
            deferred: false,
        });
    if let Some(branch) = branch.filter(|branch| !offer.branches.iter().any(|name| name == branch))
    {
        offer.branches.push(branch.to_owned());
    } else if !offer.deferred {
        return Ok(());
    }
    offer.deferred = false;
    save(tonk, &offer).await
}

async fn save(tonk: &TonkState, offer: &Offer) -> Result<(), TonkWorkerError> {
    let bytes = serde_json::to_vec(&offer).map_err(super::agent_connections::failure)?;
    tonk.profile
        .secrets()
        .site(offer_site(tonk))
        .save(bytes)
        .perform(&tonk.profile)
        .await
        .map_err(super::agent_connections::failure)
}

async fn stored(tonk: &TonkState) -> Result<Option<Offer>, TonkWorkerError> {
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
    Ok(Some(offer))
}

async fn offer(tonk: &TonkState) -> Result<Option<Offer>, TonkWorkerError> {
    let Some(mut offer) = stored(tonk).await? else {
        return Ok(None);
    };
    offer
        .branches
        .retain(|branch| *branch != tonk.active_branch);
    let root = super::identity::load_record(tonk).await?;
    if offer.deferred
        || root.is_none()
        || offer.branches.is_empty()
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
            synced: row.mountable,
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
    let mut seen: std::collections::BTreeSet<_> = on_branch(tonk, &tonk.active_branch)
        .await?
        .into_iter()
        .map(|space| space.subject)
        .collect();
    let mut spaces = Vec::new();
    for branch in &offer.branches {
        for space in on_branch(tonk, branch).await? {
            if seen.insert(space.subject.clone()) {
                spaces.push(space);
            }
        }
    }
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
        decide(self, command.account.0, Some(command.space.0)).await
    }
}

#[dialog_capability::provider]
impl dialog_capability::Provider<tonk_schema::command::DeferBrowserSpaces> for super::CommandEnv {
    async fn execute(
        &self,
        command: tonk_schema::command::DeferBrowserSpaces,
    ) -> tonk_schema::invocation::Outcome {
        decide(self, command.account.0, None).await
    }
}

async fn decide(
    env: &super::CommandEnv,
    account: dialog_corpus::Entity,
    selected: Option<dialog_corpus::Entity>,
) -> tonk_schema::invocation::Outcome {
    use tonk_schema::invocation::{Done, Failure};

    let transition = env.state().read().await.profile_transition.clone();
    let _guard = transition.lock().await;
    let tonk = env.state().read().await;
    if !env.from_profile() || env.origin().branch != tonk.active_branch {
        return Err(Failure::new("Reopen the hub for the active account."));
    }
    let mut offer = offer(&tonk)
        .await
        .map_err(Failure::new)?
        .ok_or_else(|| Failure::new("There are no browser spaces to add."))?;
    if account != offer.account.this() {
        return Err(Failure::new("The signed-in account changed."));
    }
    let Some(space) = selected else {
        offer.deferred = true;
        save(&tonk, &offer).await.map_err(Failure::new)?;
        return Done::with(offer.account.this());
    };
    let subject: Did = space.to_string().parse().map_err(Failure::new)?;
    let mut source = None;
    for branch in &offer.branches {
        if on_branch(&tonk, branch)
            .await
            .map_err(Failure::new)?
            .iter()
            .any(|row| row.subject == subject)
        {
            source = Some(branch);
            break;
        }
    }
    let source =
        source.ok_or_else(|| Failure::new("The space is no longer offered by this browser."))?;
    super::rotation::carry_selected(&tonk, source, &subject)
        .await
        .map_err(Failure::new)?;
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    super::adopt::reconcile_account_spaces(&tonk).await;
    Done::with(subject.this())
}
