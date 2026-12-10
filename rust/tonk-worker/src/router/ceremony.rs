//! Passkey-gated commands, and how they report.
//!
//! The hub's settings page runs in a sealed guest with no `window` of
//! its own, so it cannot run WebAuthn. It asserts a command instead; the
//! handler asks the page for the passkey through the custody relay, the
//! page hands back derivation handles, and the worker does the work with
//! the account it opens from them. Progress goes on the profile overlay
//! as a [`CeremonyStatus`] row the page subscribes to. Approvals use a
//! request-specific entity so another handoff cannot supply their status.

use tonk_common::log;
use tonk_schema::invocation::{Done, Failure, Outcome};
use tonk_schema::{CeremonyStatus, ceremony, ceremony_state};

use crate::worker::TonkState;

/// Write where `ceremony` got to, replacing the last report.
pub(crate) async fn report(tonk: &TonkState, ceremony: &str, state: &str, detail: &str) {
    report_to(tonk, CeremonyStatus::ENTITY, ceremony, state, detail).await;
}

async fn report_to(tonk: &TonkState, entity: &str, ceremony: &str, state: &str, detail: &str) {
    let Ok(this) = entity.parse::<dialog_corpus::Entity>() else {
        return;
    };
    // The successful authorization detail is a callback carrying a grant.
    // It belongs in the response, never in diagnostic logs.
    if (ceremony == ceremony::AUTHORIZE_DEVICE && state == ceremony_state::DONE)
        || (ceremony == ceremony::AUTHORIZE_AGENT && detail.contains("lend."))
    {
        log!("{ceremony}: {state}");
    } else {
        log!("{ceremony}: {state} {detail}");
    }
    if let Err(error) = tonk
        .reactor
        .profile_repository()
        .branch(&tonk.active_branch)
        .overlay()
        .assert(CeremonyStatus::new(this, ceremony, state, detail))
        .write()
        .perform(&tonk.operator)
        .await
    {
        log!("{ceremony}: the status was not published: {error}");
    }
}

// Keep approval progress separate from earlier requests and other tabs. The
// settings element derives the same entity from the unencoded request fields.
pub(super) fn authorization_entity(authorization: &tonk_worker_api::DeviceAuthorization) -> String {
    let request = serde_json::to_vec(&[&authorization.audience, &authorization.callback])
        .expect("strings serialize as JSON");
    format!("urn:tonk:approval:{}", bs58::encode(request).into_string())
}

pub(super) async fn report_authorization(
    tonk: &TonkState,
    authorization: &tonk_worker_api::DeviceAuthorization,
    state: &str,
    detail: &str,
) {
    report_to(
        tonk,
        &authorization_entity(authorization),
        ceremony::AUTHORIZE_DEVICE,
        state,
        detail,
    )
    .await;
    // Custody replies run outside the command dispatcher. An overlay write
    // only schedules a poll, so publish progress now rather than waiting for
    // another request or a visibility-triggered sync to drain that queue.
    tonk.reactor.run_scheduled_polls(&tonk.operator).await;
}

/// Report that approval work started, without waiting for subscribers.
///
/// [`report_authorization`] re-evaluates every scheduled branch's
/// subscriptions before it returns. On a page with many views that took
/// over 30 seconds, all before the custody read. The status is written
/// here and the refresh runs detached, so the page still hears it
/// without another request.
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
async fn report_working(
    state: &crate::router::AppState,
    tonk: &TonkState,
    authorization: &tonk_worker_api::DeviceAuthorization,
) {
    report_to(
        tonk,
        &authorization_entity(authorization),
        ceremony::AUTHORIZE_DEVICE,
        ceremony_state::WORKING,
        "",
    )
    .await;
    let state = state.clone();
    crate::detach(async move {
        let tonk = state.read().await;
        tonk.reactor.run_scheduled_polls(&tonk.operator).await;
    });
}

/// Ask the page for the passkey, reporting the ask and its failure. On
/// a host with no page the ask fails and the failure is reported — the
/// ceremony refuses visibly rather than silently not existing.
///
/// The outcome is only whether the page was asked. The ceremony itself
/// finishes later, in the custody reply, and reports through
/// [`CeremonyStatus`].
pub(crate) async fn ask_for_passkey(
    env: &crate::router::CommandEnv,
    ceremony: &str,
    intent: tonk_worker_api::CustodyIntent,
) -> Outcome {
    let entity = match &intent {
        tonk_worker_api::CustodyIntent::AuthorizeDevice(authorization) => {
            authorization_entity(authorization)
        }
        _ => CeremonyStatus::ENTITY.to_owned(),
    };
    let Some(client) = env.client() else {
        let tonk = env.state().read().await;
        report_to(
            &tonk,
            &entity,
            ceremony,
            ceremony_state::REFUSED,
            "no page asked for this, so no passkey can be asked for",
        )
        .await;
        return Err(Failure::new(
            "no page asked for this, so no passkey can be asked for",
        ));
    };
    let (credential_id, phrase_only) = {
        let tonk = env.state().read().await;
        report_to(
            &tonk,
            &entity,
            ceremony,
            ceremony_state::PENDING_CEREMONY,
            "",
        )
        .await;
        // A CLI authorization may use any passkey belonging to the signed-in
        // account. Pinning it to this profile's original credential prevents
        // another enrolled provider (for example 1Password) from offering its
        // passkey. The authorization handler verifies the recovered root DID
        // against this profile before minting the device grant.
        let credential_id = if matches!(&intent, tonk_worker_api::CustodyIntent::AuthorizeDevice(_))
        {
            None
        } else {
            super::identity::local_root(&tonk)
                .await
                .ok()
                .map(|root| root.credential_id)
                .filter(|id| !id.is_empty())
        };
        (
            credential_id,
            super::identity::signed_in_with_phrase(&tonk).await,
        )
    };
    if let Err(error) = super::navigate::request_webauthn_for(
        client,
        tonk_worker_api::WebAuthnKind::Custody,
        Some(intent),
        credential_id,
        phrase_only,
    )
    .await
    {
        let tonk = env.state().read().await;
        report_to(
            &tonk,
            &entity,
            ceremony,
            ceremony_state::FAILED,
            &format!("the page could not be asked for the passkey: {error}"),
        )
        .await;
        return Err(Failure::new(format!(
            "the page could not be asked for the passkey: {error}"
        )));
    }
    Done::nothing()
}

/// What a ceremony that adds a way into the account says when the
/// account is not activated yet.
pub(crate) const ACTIVATE_FIRST: &str =
    "Activate your account first: open the link in the email we sent you.";

/// Run `tonk:add-passkey`: seal the account under a second passkey.
#[dialog_capability::provider]
impl dialog_capability::Provider<tonk_schema::command::AddPasskey> for crate::router::CommandEnv {
    async fn execute(&self, _command: tonk_schema::command::AddPasskey) -> Outcome {
        let addition = {
            let tonk = self.state().read().await;
            let Ok(root) = super::identity::local_root(&tonk).await else {
                report(
                    &tonk,
                    ceremony::ADD_PASSKEY,
                    ceremony_state::REFUSED,
                    "no account is signed in on this profile",
                )
                .await;
                return Err(Failure::new("no account is signed in on this profile"));
            };
            let Ok(origin) = super::customer::service_origin() else {
                report(
                    &tonk,
                    ceremony::ADD_PASSKEY,
                    ceremony_state::REFUSED,
                    "the sync service is unknown",
                )
                .await;
                return Err(Failure::new("the sync service is unknown"));
            };
            // A passkey added before the account is activated could not
            // be provisioned, so it would open the account only on this
            // device. Refused before the passkey is asked for.
            if !super::customer::is_active(&tonk).await {
                report(
                    &tonk,
                    ceremony::ADD_PASSKEY,
                    ceremony_state::REFUSED,
                    ACTIVATE_FIRST,
                )
                .await;
                return Err(Failure::new(ACTIVATE_FIRST));
            }
            tonk_worker_api::PasskeyAddition {
                account_did: root.root_did.to_string(),
                endpoint: format!("{}ucan/", origin),
                created_on: None,
            }
        };
        // The new passkey is sealed in the custody reply, which reports
        // through `CeremonyStatus`, not this outcome.
        ask_for_passkey(
            self,
            ceremony::ADD_PASSKEY,
            tonk_worker_api::CustodyIntent::AddPasskey(addition),
        )
        .await
    }
}

/// Why this account may not set up a recovery phrase, or `None` when it
/// may: it must be active, and must not have one already. Checked before
/// anything else, so the person is told what to do about their account
/// rather than about the environment.
pub(crate) async fn recovery_phrase_refusal(
    tonk: &crate::worker::TonkState,
) -> Option<&'static str> {
    if !super::customer::is_active(tonk).await {
        return Some(ACTIVATE_FIRST);
    }
    match super::account_state::recovery_phrase(tonk).await {
        Ok(None) => None,
        Ok(Some(_)) => {
            Some("This account already has a recovery phrase, and it cannot be replaced.")
        }
        Err(_) => Some("the account's recovery phrase could not be checked"),
    }
}

/// What setting up a recovery phrase needs, or why it is refused.
async fn recovery_phrase_addition(
    tonk: &crate::worker::TonkState,
) -> Result<tonk_worker_api::RecoveryPhraseAddition, &'static str> {
    let root = super::identity::local_root(tonk)
        .await
        .map_err(|_| "no account is signed in on this profile")?;
    if let Some(refusal) = recovery_phrase_refusal(tonk).await {
        return Err(refusal);
    }
    let origin = super::customer::service_origin().map_err(|_| "the sync service is unknown")?;
    Ok(tonk_worker_api::RecoveryPhraseAddition {
        account_did: root.root_did.to_string(),
        endpoint: format!("{}ucan/", origin),
    })
}

/// Run `tonk:add-recovery-phrase`: seal the account under the phrase the
/// page staged. Refused, before the passkey is asked for, for an account
/// that is not active or already has a phrase.
#[dialog_capability::provider]
impl dialog_capability::Provider<tonk_schema::command::AddRecoveryPhrase>
    for crate::router::CommandEnv
{
    async fn execute(&self, _command: tonk_schema::command::AddRecoveryPhrase) -> Outcome {
        let addition = {
            let tonk = self.state().read().await;
            match recovery_phrase_addition(&tonk).await {
                Ok(addition) => addition,
                Err(reason) => {
                    report(
                        &tonk,
                        ceremony::ADD_RECOVERY_PHRASE,
                        ceremony_state::REFUSED,
                        reason,
                    )
                    .await;
                    return Err(Failure::new(reason));
                }
            }
        };
        // Sealing runs in the custody reply, which reports through
        // `CeremonyStatus`, not this outcome.
        ask_for_passkey(
            self,
            ceremony::ADD_RECOVERY_PHRASE,
            tonk_worker_api::CustodyIntent::AddRecoveryPhrase(addition),
        )
        .await
    }
}

/// Decode optional account constraints without accepting malformed constraints.
pub(crate) struct AuthorizeDeviceRequest(tonk_worker_api::DeviceAuthorization);
impl crate::reactor::Decode for AuthorizeDeviceRequest {
    fn concepts() -> Vec<&'static dialog_query::ConceptDescriptor> {
        <tonk_schema::command::AuthorizeDevice as crate::reactor::Decode>::concepts()
    }
    fn decode(_entity: dialog_corpus::Entity, facts: &[dialog_corpus::Fact]) -> Option<Self> {
        decode_authorization(facts).map(Self)
    }
}
impl dialog_capability::Command for AuthorizeDeviceRequest {
    type Input = Self;
    type Output = tonk_schema::invocation::Outcome;
}

fn decode_authorization(
    facts: &[dialog_corpus::Fact],
) -> Option<tonk_worker_api::DeviceAuthorization> {
    use crate::reactor::Decode as _;
    let entity = facts.first()?.of.clone();
    // An absent optional field is unbound in the transient decoder. Decode
    // the original login shape only when no constraint was supplied; an
    // invalid supplied constraint must never fall back to unrestricted login.
    let command = if facts
        .iter()
        .any(|artifact| artifact.the.to_string() == "xyz.tonk.authorize-device/expected-account")
    {
        tonk_schema::command::AuthorizeDevice::decode(entity, facts)?
    } else {
        let legacy = tonk_schema::command::legacy::AuthorizeDevice::decode(entity, facts)?;
        tonk_schema::command::AuthorizeDevice {
            this: legacy.this,
            audience: legacy.audience,
            callback: legacy.callback,
            name: legacy.name,
            expected_account: None,
        }
    };
    let callback = bs58::decode(&command.callback.0).into_vec().ok()?;
    Some(tonk_worker_api::DeviceAuthorization {
        audience: command.audience.0.to_string(),
        callback: String::from_utf8(callback).ok()?,
        name: command.name.0,
        expected_account: command
            .expected_account
            .map(|account| account.0.to_string()),
    })
}

/// Run `tonk:authorize-device`: delegate the account to a waiting
/// process. Unparseable audience/callback/name skip with a log; an
/// undeliverable callback is refused before anyone touches a passkey.
#[dialog_capability::provider]
impl dialog_capability::Provider<AuthorizeDeviceRequest> for crate::router::CommandEnv {
    async fn execute(&self, command: AuthorizeDeviceRequest) -> Outcome {
        let authorization = command.0;
        // Refuse a callback the grant could never be delivered to
        // before asking anyone to touch a passkey.
        if let Err(error) = tonk_worker_api::callback::delivery_url(&authorization.callback, &[]) {
            let tonk = self.state().read().await;
            report_authorization(&tonk, &authorization, ceremony_state::REFUSED, &error).await;
            // The refusal is a fixed sentence; it never quotes the callback.
            return Err(Failure::new(error));
        }
        // The grant is minted in the custody reply, which reports through
        // `CeremonyStatus`, not this outcome.
        ask_for_passkey(
            self,
            ceremony::AUTHORIZE_DEVICE,
            tonk_worker_api::CustodyIntent::AuthorizeDevice(authorization),
        )
        .await
    }
}

/// Mint the `account -> device` grant with the root the passkey
/// recovered, register the device in the account space, and answer
/// with the callback URL the page must go to. The page navigates: the
/// custody reply is what it is waiting on, and the status row carries
/// the same target for the guest that asked.
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
pub(crate) async fn authorize_device(
    state: &crate::router::AppState,
    custodian: &tonk_identity::custodian::Custodian,
    authorization: tonk_worker_api::DeviceAuthorization,
) -> Result<String, String> {
    let mut timing = super::link_timing::LinkTiming::new("approval", "authorize");
    let outcome = authorize_device_inner(state, custodian, &authorization).await;
    timing.next("reply");
    finish_authorization(state, authorization, outcome)
}

/// Deliver the completed custody result independently of its UI projection.
/// Registration must finish before this is called. A busy application lock or
/// subscription poll must not turn an already-published grant into a timeout.
#[cfg(any(test, all(target_arch = "wasm32", target_os = "unknown")))]
pub(super) fn finish_authorization(
    state: &crate::router::AppState,
    authorization: tonk_worker_api::DeviceAuthorization,
    outcome: Result<String, String>,
) -> Result<String, String> {
    let state = state.clone();
    let report = outcome.clone();
    crate::detach(async move {
        let mut timing = super::link_timing::LinkTiming::new("approval-status", "state-lock");
        let tonk = state.read().await;
        timing.next("publish-status");
        match report {
            Ok(target) => {
                report_authorization(&tonk, &authorization, ceremony_state::DONE, &target).await;
            }
            Err(error) => {
                report_authorization(&tonk, &authorization, ceremony_state::FAILED, &error).await;
            }
        }
    });
    outcome
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
async fn authorize_device_inner(
    state: &crate::router::AppState,
    custodian: &tonk_identity::custodian::Custodian,
    authorization: &tonk_worker_api::DeviceAuthorization,
) -> Result<String, String> {
    use dialog_varsig::Principal as _;

    let mut timing = super::link_timing::LinkTiming::new("approval-work", "start-status-lock");

    {
        let tonk = state.read().await;
        timing.next("start-status-publish");
        report_working(state, &tonk, authorization).await;
    }
    timing.next("custody-read");
    let account = super::custody::held_account(custodian).await?;
    timing.next("derive-signer");
    let dialog_credentials::Signer::Ed25519(root) = account
        .signer()
        .await
        .map_err(|error| format!("the account signer did not derive: {error:#}"))?;
    timing.next("local-root-lock");
    let linked = {
        let tonk = state.read().await;
        timing.next("local-root-read");
        super::identity::local_root(&tonk)
            .await
            .map_err(|error| format!("no account is signed in on this profile: {error}"))?
            .root_did
    };
    if root.did() != linked {
        return Err("this passkey belongs to a different account".into());
    }
    if let Some(expected) = &authorization.expected_account
        && root.did().as_str() != expected
    {
        return Err(format!(
            "this handoff requires account {expected}; the unlocked passkey belongs to {}",
            root.did()
        ));
    }
    let audience: dialog_varsig::Did = authorization
        .audience
        .parse()
        .map_err(|error| format!("the device DID is invalid: {error:?}"))?;
    let origin = super::customer::service_origin().map_err(|error| error.to_string())?;
    // The sync endpoint the grant's signed `meta` names: the provider
    // the account registered with, so every attach path hands out the
    // one recorded address. Only an unattached profile falls back to
    // the deployment's own endpoint.
    timing.next("provider");
    let remote = {
        let tonk = state.read().await;
        super::account::provider(&tonk)
            .await
            .unwrap_or_else(|| format!("{}ucan/", origin))
    };
    timing.next("sign-grant");
    let authorized = tonk_identity::ceremony::authorize_device(root, audience, &remote)
        .await
        .map_err(|error| format!("the device grant did not sign: {error:#}"))?;
    // Only this browser, the side that mints the grant, knows the
    // device's label, so it records the device row. The row is published
    // behind the grant: the service checks the chain, not the row.
    timing.next("register-device");
    let attachment_id = super::account_devices::register_then_publish(
        state,
        super::account_devices::RegisterDeviceRequest {
            did: authorization.audience.clone(),
            name: authorization.name.clone(),
            delegation_hex: authorized.delegation_hex.clone(),
        },
    )
    .await
    .map_err(|error| format!("the device was not registered: {error}"))?;
    timing.next("encode-callback");
    let payload = serde_json::json!({
        "delegationHex": authorized.delegation_hex,
        // The grant's signed meta is the authoritative address; this
        // field is the carrier for CLIs from before the meta rode the
        // delegation, whose schema requires it.
        "remote": remote,
        "credentialId": authorized.root_did,
        "attachmentId": attachment_id,
    })
    .to_string();
    let encoded = {
        use base64::Engine as _;
        base64::engine::general_purpose::STANDARD.encode(payload)
    };
    // Back to the task page, which says the device is connected.
    let redirect = connected_return(&origin, &authorization.name);
    tonk_worker_api::callback::delivery_url(
        &authorization.callback,
        &[("authorize", &encoded), ("redirect", &redirect)],
    )
}

/// Where a device's callback sends the browser once it has the grant: the
/// device task page, carrying the device's name so "device connected" can
/// name it. The callback adds the outcome (`link=ok`) to this address.
#[cfg_attr(
    not(all(target_arch = "wasm32", target_os = "unknown")),
    allow(dead_code)
)]
fn connected_return(origin: &url::Url, name: &str) -> String {
    let mut page = origin.clone();
    page.set_path("/settings/link");
    page.set_query(None);
    page.set_fragment(None);
    page.query_pairs_mut().append_pair("name", name);
    page.to_string()
}

#[cfg(test)]
mod connected_return_tests {
    use super::connected_return;

    #[dialog_common::test]
    fn it_carries_the_device_name_back_to_the_task_page() {
        assert_eq!(
            connected_return(
                &url::Url::parse("https://tonk.example/").unwrap(),
                "Jack’s laptop & co"
            ),
            "https://tonk.example/settings/link?name=Jack%E2%80%99s+laptop+%26+co"
        );
    }
}

#[cfg(test)]
mod authorization_tests {
    use super::decode_authorization;
    use dialog_corpus::{Fact, Value};

    // WEB-10: progress from the custody message path must reach the page
    // without a later HTTP request, sync heartbeat, or visibility event.
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    #[dialog_common::test]
    async fn approval_reports_reach_subscribers_without_a_dispatcher_turn() {
        use dialog_query::{ConceptQuery, Query};
        use tonk_schema::{CeremonyStatus, ceremony_state};

        let tonk = crate::router::tests::test_state().await;
        let request = tonk_worker_api::DeviceAuthorization {
            audience: "did:key:test".into(),
            callback: "http://127.0.0.1:1234/".into(),
            name: "test connection".into(),
            expected_account: None,
        };
        let mut subscription = tonk
            .reactor
            .profile_repository()
            .branch(&tonk.active_branch)
            .subscribe(ConceptQuery::from(Query::<CeremonyStatus>::default()))
            .perform(&tonk.operator)
            .await
            .unwrap();
        while subscription.try_recv().is_ok() {}
        for state in [
            ceremony_state::PENDING_CEREMONY,
            ceremony_state::WORKING,
            ceremony_state::DONE,
            ceremony_state::FAILED,
        ] {
            super::report_authorization(&tonk, &request, state, "").await;
            let frame = subscription
                .try_recv()
                .expect("a ceremony report must broadcast before returning");
            let frame = String::from_utf8_lossy(&frame);
            assert!(frame.contains(state), "missing {state}: {frame}");
            assert!(
                frame.contains(&super::authorization_entity(&request)),
                "{frame}"
            );
        }
    }

    // The approval path does not wait for the subscription refresh, but
    // the page still hears that work started without another request.
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    #[dialog_common::test]
    async fn approval_work_reports_progress_without_waiting_for_subscribers() {
        use dialog_query::{ConceptQuery, Query};
        use tonk_schema::{CeremonyStatus, ceremony_state};

        let state = std::sync::Arc::new(crate::StateLock::new(
            crate::router::tests::test_state().await,
        ));
        let request = tonk_worker_api::DeviceAuthorization {
            audience: "did:key:test".into(),
            callback: "http://127.0.0.1:1234/".into(),
            name: "test connection".into(),
            expected_account: None,
        };
        let mut subscription = {
            let tonk = state.read().await;
            tonk.reactor
                .profile_repository()
                .branch(&tonk.active_branch)
                .subscribe(ConceptQuery::from(Query::<CeremonyStatus>::default()))
                .perform(&tonk.operator)
                .await
                .unwrap()
        };
        while subscription.try_recv().is_ok() {}
        {
            let tonk = state.read().await;
            super::report_working(&state, &tonk, &request).await;
        }
        let frame = subscription
            .recv()
            .await
            .expect("the detached refresh broadcasts the progress");
        let frame = String::from_utf8_lossy(&frame);
        assert!(frame.contains(ceremony_state::WORKING), "{frame}");
        assert!(
            frame.contains(&super::authorization_entity(&request)),
            "{frame}"
        );
    }

    /// A callback the grant could never reach is refused before anyone
    /// is asked for a passkey, and the outcome says why.
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    #[dialog_common::test]
    async fn it_fails_an_authorization_whose_callback_cannot_receive_a_grant() {
        let state = crate::router::command::tests::native::test_state().await;
        let env = crate::router::CommandEnv::new(
            state.clone(),
            crate::router::CommandOrigin {
                client: Some(crate::router::ClientId("page".into())),
                ..Default::default()
            },
        );
        let command = super::AuthorizeDeviceRequest(tonk_worker_api::DeviceAuthorization {
            audience: "did:key:test".into(),
            callback: "http://example.test/".into(),
            name: "test connection".into(),
            expected_account: None,
        });
        let outcome =
            dialog_capability::Provider::<super::AuthorizeDeviceRequest>::execute(&env, command)
                .await;
        assert!(
            matches!(&outcome, Err(failure) if failure.0.contains("neither a Tonk loopback")),
            "{outcome:?}"
        );
    }

    /// Adding a passkey to a profile with no account fails before the
    /// page is asked for anything.
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    #[dialog_common::test]
    async fn it_fails_to_add_a_passkey_without_an_account() {
        let state = crate::router::command::tests::native::test_state().await;
        let env = crate::router::CommandEnv::new(
            state.clone(),
            crate::router::CommandOrigin {
                client: Some(crate::router::ClientId("page".into())),
                ..Default::default()
            },
        );
        let command = tonk_schema::command::AddPasskey {
            this: "id:add-passkey".parse().unwrap(),
            account: tonk_schema::domain::command::current::add_passkey::Account(
                "did:key:test".parse().unwrap(),
            ),
        };
        let outcome =
            dialog_capability::Provider::<tonk_schema::command::AddPasskey>::execute(&env, command)
                .await;
        assert!(
            matches!(&outcome, Err(failure) if failure.0.contains("no account is signed in")),
            "{outcome:?}"
        );
    }

    #[test]
    fn approval_progress_is_scoped_to_the_request() {
        let mut request = tonk_worker_api::DeviceAuthorization {
            audience: "did:key:test".into(),
            callback: "https://example.test/callback?request=1".into(),
            name: "Tonk connection".into(),
            expected_account: None,
        };
        let entity = super::authorization_entity(&request);
        // Shared with approval-progress.test.mjs, including the JSON encoding.
        assert_eq!(
            entity,
            "urn:tonk:approval:q5ieDH7i7UxzSkRNRGzuyDmYp5EvkdFMK3Xbzs7kzj2N354oyxRSb5xCqx2pBRNmmPRTa3UCjAE5Byv"
        );
        assert!(entity.parse::<dialog_corpus::Entity>().is_ok());
        request.callback.push('2');
        assert_ne!(entity, super::authorization_entity(&request));
        request.callback.pop();
        request.audience = "did:key:other".into();
        assert_ne!(entity, super::authorization_entity(&request));
    }

    #[dialog_common::test]
    fn agent_handoff_authorization_preserves_optional_constraint() {
        let did = "did:key:z6MkhaXgBZDvotDkL5257faiztiGiC2QtKLGpbnnEGta2doK";
        let mut facts = vec![
            ("audience", Value::Entity(did.parse().unwrap())),
            (
                "callback",
                Value::String(bs58::encode("http://127.0.0.1:1234").into_string()),
            ),
            ("name", Value::String("terminal".into())),
        ]
        .into_iter()
        .map(|(field, value)| Fact {
            the: format!("xyz.tonk.authorize-device/{field}")
                .parse()
                .unwrap(),
            of: "urn:test:approval".parse().unwrap(),
            is: value,
            cause: None,
        })
        .collect::<Vec<_>>();
        assert_eq!(decode_authorization(&facts).unwrap().expected_account, None);
        facts.push(Fact {
            the: "xyz.tonk.authorize-device/expected-account"
                .parse()
                .unwrap(),
            of: "urn:test:approval".parse().unwrap(),
            is: Value::Entity(did.parse().unwrap()),
            cause: None,
        });
        assert_eq!(
            decode_authorization(&facts)
                .unwrap()
                .expected_account
                .as_deref(),
            Some(did)
        );
        facts.last_mut().unwrap().is = Value::String("invalid account".into());
        assert!(
            decode_authorization(&facts).is_none(),
            "a malformed constraint must not fall back to ordinary login"
        );
    }
}
