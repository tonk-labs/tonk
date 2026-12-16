//! Personal links are account-private. Only the active profile can ask its
//! device to sign, and only its trusted service receives the request.
use super::{
    CommandEnv,
    create_invite::{RemoteRequirement, resolve_remote_url},
    email_invitation, http,
};
use anyhow::{Result, ensure};
use dialog_capability::Provider;
use dialog_repository::RepositoryExt as _;
use dialog_ucan_core::time::Timestamp;
use dialog_varsig::Did;
use serde::Deserialize;
use serde_json::{Value, json};
use tonk_invite::personal::{Action, Admission, Device, Impact, Link, Scope, Slot};
use tonk_schema::{
    command::{PersonalInvite, PersonalInviteResult},
    domain::personal_invite::Answer,
    invocation::{Done, Failure, Outcome},
    prelude::DidExt as _,
};
use url::Url;

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "camelCase", deny_unknown_fields)]
enum Operation {
    Claim { fragment: String },
    Poll { slot: Slot },
    Manage { space: Did, action: Management },
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
enum Management {
    Inspect,
    Create(Scope),
    Sync,
    Rotate(u32),
}

async fn post(url: &Url, bytes: Vec<u8>) -> Result<Value> {
    let response = http::post_cbor(url, &bytes).await?;
    Ok(serde_json::from_slice(&response.body)?)
}

fn status(error: &anyhow::Error) -> u16 {
    match error.downcast_ref::<http::HttpError>() {
        Some(http::HttpError::Upstream(failure)) => failure.status,
        _ => 503,
    }
}

async fn run(env: &CommandEnv, command: &PersonalInvite) -> Result<Value> {
    let root = email_invitation::account(env, &command.account.0.to_string()).await?;
    let tonk = env.state().read().await.clone();
    let origin = email_invitation::origin(&tonk).await?;
    let endpoint = super::customer::ucan_endpoint(&origin)?;
    let config: tonk_worker_api::DeploymentConfig =
        serde_json::from_slice(&http::get(&origin.join(".well-known/tonk")?).await?.body)?;
    let service = config
        .service_did
        .ok_or_else(|| anyhow::anyhow!("missing service"))?
        .parse()?;
    let signer = tonk.profile.credential().signer().clone();
    let device = Device {
        account: &root.root_did,
        signer: &signer,
        identity: Some(&root.delegation),
        service: &service,
    };
    let operation: Operation = serde_json::from_str(&command.request.0)?;
    let (slot, action) = match operation {
        Operation::Claim { fragment } => {
            let mut url = origin.join("join")?;
            url.set_fragment(Some(&fragment));
            let link = Link::parse(&url)?;
            (link.slot, Action::Claim { token: link.token })
        }
        Operation::Poll { slot } => (slot, Action::Poll),
        Operation::Manage { space, action } => {
            let key = space.repo_key().to_owned();
            let repository = tonk
                .profile
                .space(&key)
                .load()
                .perform(&tonk.operator)
                .await?;
            let RemoteRequirement::Ready(remote) = resolve_remote_url(&tonk, &repository).await?
            else {
                anyhow::bail!("no upstream")
            };
            ensure!(
                remote.access_url.origin() == origin.origin(),
                "different provider"
            );
            let scope = dialog_ucan::Scope {
                subject: dialog_ucan_core::subject::Subject::Specific(space.clone()),
                command: dialog_ucan_core::command::Command(vec!["use".into()]),
                parameters: Default::default(),
            };
            let path = super::agent_connections::issuer_ancestors(
                &tonk,
                &[scope],
                Timestamp::now(),
                Timestamp::five_minutes_from_now(),
            )
            .await?
            .remove(0);
            let slot = Slot {
                space,
                inviter: root.root_did.clone(),
            };
            let impact: Impact = match action {
                Management::Rotate(_) | Management::Sync => {
                    let generation = if let Management::Rotate(n) = action {
                        Some(n)
                    } else {
                        None
                    };
                    device
                        .sync(&slot, &path, &endpoint, generation, |bytes| {
                            post(&endpoint, bytes)
                        })
                        .await?
                }
                other => {
                    let action = if let Management::Create(scope) = other {
                        Action::Get {
                            scope,
                            expires: None,
                        }
                    } else {
                        Action::Inspect
                    };
                    let bytes = device.request(slot.clone(), action, Some(&path)).await?;
                    match post(&endpoint, bytes).await {
                        Err(e) if status(&e) == 410 && matches!(other, Management::Inspect) => {
                            return Ok(json!({"state":"empty"}));
                        }
                        response => serde_json::from_value(response?)?,
                    }
                }
            };
            let link = impact.link.map(|link| link.url(&origin)).transpose()?;
            return Ok(
                json!({"state":"ready","url":link.map(|url|url.to_string()),"generation":impact.generation,
                "scope":impact.scope,"expires":impact.expires,"frozen":impact.frozen,"pending":impact.pending.len(),
                "issued":impact.issued.len(),"declined":impact.declined.len()}),
            );
        }
    };
    let bytes = device.request(slot.clone(), action, None).await?;
    let admission: Admission = serde_json::from_value(post(&endpoint, bytes).await?)?;
    let Some(invite) = admission.receive(&slot, &root.root_did, &endpoint).await? else {
        return Ok(json!({"state":"waiting","slot":slot}));
    };
    let url = invite.to_url(origin.join("join")?.as_str())?;
    let current = env.state().read().await;
    ensure!(
        current.active_branch == env.origin().branch
            && super::identity::local_root(&current).await?.bytes == root.bytes,
        "profile changed"
    );
    let outcome = super::join::join_invite(&current, &url)
        .await
        .map_err(crate::TonkWorkerError::from)?;
    Ok(json!({"state":"joined","key":outcome.key}))
}

#[dialog_capability::provider]
impl Provider<PersonalInvite> for CommandEnv {
    async fn execute(&self, command: PersonalInvite) -> Outcome {
        if !self.from_profile() {
            return Err(Failure::new("Personal links require a profile"));
        }
        let result = run(self, &command).await;
        let answer = match &result {
            Ok(value) => value.clone(),
            Err(error) => json!({"state":"error","status":status(error)}),
        };
        let tonk = self.state().read().await;
        let written = tonk
            .reactor
            .profile_repository()
            .branch(&self.origin().branch)
            .overlay()
            .assert(PersonalInviteResult {
                this: command.this.clone(),
                result: Answer(answer.to_string()),
            })
            .write()
            .perform(&tonk.operator)
            .await;
        if result.is_err() || written.is_err() {
            return Err(Failure::new("Personal invitation could not be completed"));
        }
        Done::with(command.this)
    }
}
