//! Getting the account's encryption key onto a device that needs it.
//!
//! A passkey account's secret only exists inside a WebAuthn assertion on
//! a page, so the ceremonies that need it ask the page that originated
//! the operation to run one. Taking a space or an invite principal into
//! custody needs none of this: dialog seals the key to the account's own
//! DID.

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
use crate::router::AppState;
use crate::router::ClientId;
use tonk_common::log;

/// Ask the page to mediate a passkey so this worker can mint custody
/// material.
///
/// The worker has no `window`, so the assertion happens on the page
/// that asked for the enrollment. What comes back is two transient PRF
/// byte arrays, and this enrollment travels with the request so the
/// handoff knows what it is for. The receiver imports worker-owned
/// derivation handles before doing custody work.
pub(crate) async fn request_mediation(client: &ClientId, email: Option<String>) {
    let enrollment = tonk_worker_api::Enrollment { email };
    if let Err(error) = super::navigate::request_webauthn_with(
        client,
        tonk_worker_api::WebAuthnKind::Custody,
        Some(tonk_worker_api::CustodyIntent::Enroll(enrollment)),
        None,
    )
    .await
    {
        log!("custody: the page could not be asked to mediate: {error}");
    }
}

/// Is this SW-global message a custody handoff?
///
/// Read off the raw `JsValue`: the two PRF values are typed arrays and
/// must never pass through JSON.
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
pub(crate) fn is_custody_envelope(data: &wasm_bindgen::JsValue) -> bool {
    js_sys::Reflect::get(data, &wasm_bindgen::JsValue::from_str("type"))
        .ok()
        .and_then(|value| value.as_string())
        .is_some_and(|kind| kind == "custody")
}

/// A failed custody read, as the message to show and the reason behind it.
///
/// The handlers below answer `Result<_, String>` because they cross a
/// `postMessage` boundary that carries no Rust types. That string alone
/// lost WHY the service refused, and the page was left matching prose to
/// tell "confirm your email" from "check your connection" -- so a
/// reworded refusal silently became the wrong instruction. The code
/// travels beside the message and the page branches on it instead.
///
/// Prefixed rather than parallel-plumbed: the alternative is retyping
/// every handler and the dispatch between them to move one tag.
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
fn refusal(context: &str, error: &tonk_identity::Error) -> String {
    match tonk_identity::custody::denial_of(error) {
        Some(denial) => format!("{}\u{1f}{denial}", denial.code()),
        None => format!("{context}: {error:#}"),
    }
}

/// The `(code, message)` a [`refusal`] carries, for the reply.
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
fn split_refusal(error: &str) -> (Option<&str>, &str) {
    match error.split_once('\u{1f}') {
        Some((code, message)) => (Some(code), message),
        None => (None, error),
    }
}

/// Take the page's transient PRF bytes, import derivation handles, do
/// the work that needs them, and drop them.
///
/// The page mediates WebAuthn and nothing else. This is the only place a
/// custodian exists, and it exists for the length of one request — the
/// reply goes back over the transferred port, and the custodian is
/// dropped when this returns.
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
pub(crate) async fn receive(
    state: AppState,
    source: Option<ClientId>,
    data: wasm_bindgen::JsValue,
    ports: js_sys::Array,
) {
    use wasm_bindgen::{JsCast, JsValue};

    let Some(port) = ports.get(0).dyn_into::<web_sys::MessagePort>().ok() else {
        log!("custody: handoff arrived with no reply port; dropping");
        return;
    };

    // Only device and agent approval opt into progress. Keep other custody
    // ceremonies on their established protocol and lifetime.
    let request = js_sys::Reflect::get(&data, &"request".into()).unwrap_or(JsValue::UNDEFINED);
    let approval = matches!(
        js_sys::Reflect::get(&request, &"kind".into())
            .ok()
            .and_then(|value| value.as_string())
            .as_deref(),
        Some("authorize-device" | "authorize-agent" | "revoke-agent")
    );
    let progress_requested = js_sys::Reflect::get(&data, &"progress".into())
        .ok()
        .and_then(|value| value.as_bool())
        == Some(true);
    // The guard is owned by receive and its message event's waitUntil. Its
    // progress is independent of background sync and stops on every exit.
    let _progress = if approval && progress_requested {
        tonk_identity::handoff::CustodyProgress::start(&port).ok()
    } else {
        None
    };
    let operation_state = state.clone();
    let operation = async {
        let state = operation_state;
        let context_current = match source.as_ref() {
            Some(client) => {
                let tonk = state.read().await;
                super::session::client_context_is_current(&tonk, client).await
            }
            None => true,
        };
        if !context_current {
            Err("profile changed; reload required".to_string())
        } else {
            match custodian_from(&data).await {
                Ok(custodian) => perform(state, source.as_ref(), &data, custodian).await,
                Err(error) => Err(error),
            }
        }
    };
    // Bound the WHOLE approval, including lock waits, key import and status
    // publication. Dropping it prevents a late success after this reply.
    // Leave room inside the receivers' five-minute lifetime for the passkey
    // and for importing the published grant.
    let answer = if approval {
        complete_authorization(
            &state,
            &request,
            operation,
            web_time::Duration::from_secs(120),
            web_time::Duration::from_secs(5),
        )
        .await
    } else {
        operation.await
    };

    let reply = js_sys::Object::new();
    match answer {
        Ok(value) => {
            let _ = js_sys::Reflect::set(&reply, &JsValue::from_str("ok"), &value);
        }
        Err(error) => {
            log!("custody: {error}");
            let (code, message) = split_refusal(&error);
            let _ = js_sys::Reflect::set(
                &reply,
                &JsValue::from_str("error"),
                &JsValue::from_str(message),
            );
            // Present only when the service said why. The page shows the
            // step that clears it rather than guessing from the sentence.
            if let Some(code) = code {
                let _ = js_sys::Reflect::set(
                    &reply,
                    &JsValue::from_str("code"),
                    &JsValue::from_str(code),
                );
            }
        }
    }
    if let Err(error) = port.post_message(&reply) {
        log!("custody: the reply did not post: {error:?}");
    }
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
async fn complete_authorization<T>(
    state: &AppState,
    request: &wasm_bindgen::JsValue,
    operation: impl std::future::Future<Output = Result<T, String>>,
    timeout: web_time::Duration,
    report_timeout: web_time::Duration,
) -> Result<T, String> {
    // Awaiting this helper drops the unfinished operation before reporting,
    // so it cannot subsequently replace the failure with a late success.
    if let Some(outcome) = authorization_deadline(operation, timeout).await {
        return outcome;
    }
    let error = "The connection took too long to finish. Start a new connection and try again.";
    let intent = serde_wasm_bindgen::from_value::<tonk_worker_api::CustodyIntent>(request.clone());
    if let Ok(
        intent @ (tonk_worker_api::CustodyIntent::AuthorizeDevice(_)
        | tonk_worker_api::CustodyIntent::AuthorizeAgent(_)
        | tonk_worker_api::CustodyIntent::RevokeAgent(_)),
    ) = intent
    {
        let report = async {
            let tonk = state.read().await;
            match &intent {
                tonk_worker_api::CustodyIntent::AuthorizeDevice(authorization) => {
                    super::ceremony::report_authorization(
                        &tonk,
                        authorization,
                        tonk_schema::ceremony_state::FAILED,
                        error,
                    )
                    .await
                }
                tonk_worker_api::CustodyIntent::RevokeAgent(request) => {
                    super::agents::withdraw::note(
                        &request.agent,
                        &request.space,
                        Some(super::agents::withdraw::Removal::Failed {
                            reason: "The removal took too long to finish. The access stays listed; try again.".into(),
                        }),
                    );
                    super::ceremony::report(
                        &tonk,
                        tonk_schema::ceremony::REVOKE_AGENT,
                        tonk_schema::ceremony_state::FAILED,
                        error,
                    )
                    .await
                }
                _ => {
                    super::ceremony::report(
                        &tonk,
                        tonk_schema::ceremony::AUTHORIZE_AGENT,
                        tonk_schema::ceremony_state::FAILED,
                        error,
                    )
                    .await
                }
            }
            Ok(())
        };
        // A stalled state lock or overlay write must not strand the terminal
        // reply again. The timeout remains authoritative even if reporting fails.
        if authorization_deadline(report, report_timeout)
            .await
            .is_none()
        {
            log!("custody: approval timeout status could not be published in time");
        }
    }
    Err(error.into())
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
async fn authorization_deadline<T>(
    operation: impl std::future::Future<Output = Result<T, String>>,
    timeout: web_time::Duration,
) -> Option<Result<T, String>> {
    let deadline = crate::sleep(timeout);
    match futures_util::future::select(std::pin::pin!(operation), std::pin::pin!(deadline)).await {
        futures_util::future::Either::Left((outcome, _)) => Some(outcome),
        futures_util::future::Either::Right(_) => None,
    }
}

#[cfg(all(test, target_arch = "wasm32", target_os = "unknown"))]
mod deadline_tests {
    use super::authorization_deadline;
    use std::{cell::Cell, rc::Rc};
    use web_time::Duration;

    #[dialog_common::test]
    async fn approval_deadline_publishes_failure_for_only_the_timed_out_request() {
        use dialog_query::{Output as _, Query};
        use tonk_schema::{CeremonyStatus, ceremony_state};
        let state = std::sync::Arc::new(crate::StateLock::new(
            crate::router::tests::test_state_without_account().await,
        ));
        let request = tonk_worker_api::DeviceAuthorization {
            audience: "did:key:test".into(),
            callback: "https://example.test/callback?request=1".into(),
            name: "Tonk connection".into(),
            expected_account: None,
        };
        let mut other = request.clone();
        other.callback.push('2');
        {
            let tonk = state.read().await;
            for approval in [&request, &other] {
                crate::router::ceremony::report_authorization(
                    &tonk,
                    approval,
                    ceremony_state::WORKING,
                    "",
                )
                .await;
            }
        }
        let encoded = serde_wasm_bindgen::to_value(
            &tonk_worker_api::CustodyIntent::AuthorizeDevice(request.clone()),
        )
        .unwrap();
        let error = super::complete_authorization(
            &state,
            &encoded,
            std::future::pending::<Result<(), String>>(),
            Duration::from_millis(5),
            Duration::from_secs(1),
        )
        .await
        .unwrap_err();
        assert!(error.contains("took too long"));
        let tonk = state.read().await;
        let session = tonk
            .reactor
            .profile_repository()
            .branch(&tonk.active_branch)
            .acquire(&tonk.operator)
            .await
            .unwrap();
        let rows: Vec<CeremonyStatus> = session
            .state
            .stack()
            .query()
            .select(Query::<CeremonyStatus>::default())
            .perform(&tonk.operator)
            .try_vec()
            .await
            .unwrap();
        let requested = crate::router::ceremony::authorization_entity(&request);
        let other = crate::router::ceremony::authorization_entity(&other);
        let row = rows
            .iter()
            .find(|row| row.this.to_string() == requested)
            .unwrap();
        assert_eq!(row.state.0, ceremony_state::FAILED);
        assert_eq!(row.detail.0, error);
        assert_eq!(
            rows.iter()
                .find(|row| row.this.to_string() == other)
                .unwrap()
                .state
                .0,
            ceremony_state::WORKING
        );
    }

    #[dialog_common::test]
    async fn approval_deadline_bounds_failure_reporting_when_the_state_is_locked() {
        let state = std::sync::Arc::new(crate::StateLock::new(
            crate::router::tests::test_state_without_account().await,
        ));
        let request =
            serde_wasm_bindgen::to_value(&tonk_worker_api::CustodyIntent::AuthorizeDevice(
                tonk_worker_api::DeviceAuthorization {
                    audience: "did:key:test".into(),
                    callback: "https://example.test/callback".into(),
                    name: "Tonk connection".into(),
                    expected_account: None,
                },
            ))
            .unwrap();
        let _locked = state.write().await;
        let completion = super::complete_authorization(
            &state,
            &request,
            std::future::pending::<Result<(), String>>(),
            Duration::from_millis(5),
            Duration::from_millis(5),
        );
        let result = authorization_deadline(completion, Duration::from_secs(1)).await;
        assert!(
            result
                .expect("status publication must not block the terminal reply")
                .unwrap_err()
                .contains("took too long")
        );
    }

    #[dialog_common::test]
    async fn approval_deadline_cancels_work_before_it_can_report_late_success() {
        struct Dropped(Rc<Cell<bool>>);
        impl Drop for Dropped {
            fn drop(&mut self) {
                self.0.set(true);
            }
        }
        let dropped = Rc::new(Cell::new(false));
        let completed = Rc::new(Cell::new(false));
        let guard = Dropped(dropped.clone());
        let finish = completed.clone();
        let operation = async move {
            let _guard = guard;
            crate::sleep(Duration::from_millis(50)).await.unwrap();
            finish.set(true);
            Ok(String::from("callback"))
        };
        let result = authorization_deadline(operation, Duration::from_millis(5)).await;
        assert!(result.is_none());
        assert!(
            dropped.get(),
            "the worker operation must be cancelled, not detached"
        );
        crate::sleep(Duration::from_millis(75)).await.unwrap();
        assert!(
            !completed.get(),
            "a timed-out approval must never report DONE later"
        );
    }

    #[dialog_common::test]
    async fn approval_deadline_preserves_completed_results_and_refusals() {
        for expected in [
            Ok(String::from("callback")),
            Err(String::from("wrong account")),
        ] {
            let result = authorization_deadline(
                std::future::ready(expected.clone()),
                Duration::from_millis(100),
            )
            .await;
            assert_eq!(result, Some(expected));
        }
    }
}

/// Do what the handoff asked for, with the handles just imported.
///
/// What the page used to do and no longer can: generate the account
/// secret, seal it under the passkey's KEK, mint the custody space's
/// consent, and pre-sign the cell write. All of it here, so the secret
/// never exists outside the worker and every call site — including the
/// four with no ceremony at hand — reaches it the same way.
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
async fn perform(
    state: AppState,
    source: Option<&ClientId>,
    data: &wasm_bindgen::JsValue,
    custodian: tonk_identity::custodian::Custodian,
) -> Result<wasm_bindgen::JsValue, String> {
    use wasm_bindgen::JsValue;

    let request =
        js_sys::Reflect::get(data, &JsValue::from_str("request")).unwrap_or(JsValue::UNDEFINED);
    let intent: tonk_worker_api::CustodyIntent = serde_wasm_bindgen::from_value(request)
        .map_err(|error| format!("the handoff carried an unreadable request: {error}"))?;

    match intent {
        tonk_worker_api::CustodyIntent::Enroll(enrollment) => {
            // Reuse before minting. A browser that already sealed an
            // account under this passkey reaches here again on the
            // resend path, and a fresh secret would derive a DIFFERENT
            // account root — enrolling it would overwrite the recovery
            // everything since the first ceremony depends on. The
            // recorded envelope is present exactly when this browser
            // enrolled before, so its absence is what makes creation
            // safe.
            let account = match recorded_account(&state, &custodian).await? {
                Some(account) => account,
                None => open(&custodian).await?,
            };
            let tonk = state.read().await;
            enroll(&tonk, &custodian, &account, enrollment.email, None).await
        }
        tonk_worker_api::CustodyIntent::CreateAccount(creation) => {
            create(&state, source, &custodian, creation).await
        }
        tonk_worker_api::CustodyIntent::Login(link) => {
            login(&state, source, &custodian, link).await
        }
        tonk_worker_api::CustodyIntent::AddPasskey(addition) => {
            // The account sheet follows the ceremony row, so the outcome is
            // reported there, done or failed, as every other ceremony is.
            let outcome = match custodian_named(data, "holder").await {
                Ok(Some(holder)) => add_passkey(&state, &custodian, &holder, addition).await,
                Ok(None) => Err("the handoff carried no holder passkey".to_string()),
                Err(error) => Err(error),
            };
            let tonk = state.read().await;
            match &outcome {
                Ok(_) => {
                    super::ceremony::report(
                        &tonk,
                        tonk_schema::ceremony::ADD_PASSKEY,
                        tonk_schema::ceremony_state::DONE,
                        "",
                    )
                    .await
                }
                Err(error) => {
                    super::ceremony::report(
                        &tonk,
                        tonk_schema::ceremony::ADD_PASSKEY,
                        tonk_schema::ceremony_state::FAILED,
                        split_refusal(error).1,
                    )
                    .await
                }
            }
            outcome
        }
        tonk_worker_api::CustodyIntent::AddRecoveryPhrase(addition) => {
            let phrase = phrase_custodian(data)
                .await?
                .ok_or_else(|| "the handoff carried no recovery phrase".to_string())?;
            add_recovery_phrase(&state, &custodian, &phrase, addition).await
        }
        tonk_worker_api::CustodyIntent::LoginWithRecoveryPhrase(link) => {
            if !matches!(custodian, tonk_identity::custodian::Custodian::Phrase(_)) {
                return Err("a recovery-phrase sign-in carried no recovery phrase".to_string());
            }
            login(&state, source, &custodian, link).await
        }
        // Both answer with where the page goes next: the guest that
        // asked is on a page the outcome retires (a purged profile, or
        // a handoff to a waiting process), and the page is what
        // navigates.
        tonk_worker_api::CustodyIntent::PurgeAccount(_) => {
            super::account_deletion::purge(&state, source, &custodian).await?;
            navigate_reply("/")
        }
        tonk_worker_api::CustodyIntent::AuthorizeDevice(authorization) => {
            let target =
                super::ceremony::authorize_device(&state, &custodian, authorization).await?;
            navigate_reply(&target)
        }
        tonk_worker_api::CustodyIntent::AuthorizeAgent(authorization) => {
            let target = super::agent_session::authorize(&state, &custodian, authorization).await?;
            navigate_reply(&target)
        }
        tonk_worker_api::CustodyIntent::RevokeAgent(request) => {
            super::agents::withdraw::authorize(&state, &custodian, request).await
        }
    }
}

/// A custody reply telling the page where to go: `{ navigate: href }`.
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
fn navigate_reply(href: &str) -> Result<wasm_bindgen::JsValue, String> {
    let reply = js_sys::Object::new();
    js_sys::Reflect::set(
        &reply,
        &wasm_bindgen::JsValue::from_str("navigate"),
        &wasm_bindgen::JsValue::from_str(href),
    )
    .map_err(|_| "the reply could not be built".to_string())?;
    Ok(reply.into())
}

/// A custody reply that reloads the initiating top-level page after the reply
/// port has delivered success. Sibling tabs are notified separately.
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
fn reload_reply() -> Result<wasm_bindgen::JsValue, String> {
    let reply = js_sys::Object::new();
    js_sys::Reflect::set(
        &reply,
        &wasm_bindgen::JsValue::from_str("reload"),
        &wasm_bindgen::JsValue::TRUE,
    )
    .map_err(|_| "the reload reply could not be built".to_string())?;
    Ok(reply.into())
}

/// The account this passkey holds, opened from its custody cell at this
/// deployment's own `/ucan/`: what every root-signed ceremony the worker
/// runs on the page's behalf starts from.
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
pub(crate) async fn held_account(
    custodian: &tonk_identity::custodian::Custodian,
) -> Result<tonk_identity::account::Account, String> {
    let endpoint = super::customer::ucan_endpoint(
        &super::customer::service_origin().map_err(|error| error.to_string())?,
    )
    .map_err(|error| error.to_string())?;
    custodian
        .account()
        .load(endpoint.to_string())
        .perform(&tonk_identity::account::Crypto)
        .await
        .map_err(|error| refusal("the custody cell did not open", &error))?
        .ok_or_else(|| "this passkey holds no account".to_string())
}

/// Seal the account a first passkey holds under a second one.
///
/// Both custodians travel in the same handoff, so the secret is opened
/// and re-sealed inside this call and exists nowhere else. The account
/// is checked against the one the caller meant to extend: a mismatched
/// assertion would otherwise seal a different account under the new
/// passkey and silently strand it.
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
async fn add_passkey(
    state: &AppState,
    added: &tonk_identity::custodian::Custodian,
    holder: &tonk_identity::custodian::Custodian,
    addition: tonk_worker_api::PasskeyAddition,
) -> Result<wasm_bindgen::JsValue, String> {
    use dialog_varsig::Principal as _;

    let account = holder
        .account()
        .load(addition.endpoint.clone())
        .perform(&tonk_identity::account::Crypto)
        .await
        .map_err(|error| refusal("the custody cell did not open", &error))?
        .ok_or_else(|| "that passkey has published no account".to_string())?;

    let root = account
        .signer()
        .await
        .map_err(|error| format!("the account signer did not derive: {error:#}"))?;
    if root.did().to_string() != addition.account_did {
        return Err("the asserted passkey unlocks a different account".to_string());
    }

    // The same secret, sealed again: either passkey opens the account
    // from here on.
    let sealed = added
        .account()
        .adopt(account.into_secret())
        .perform(&tonk_identity::account::Crypto)
        .await
        .map_err(|error| format!("the account did not seal under the new passkey: {error:#}"))?;

    let tonk = state.read().await;
    add_custodian(
        &tonk,
        added,
        &sealed,
        AddedCustodian::Passkey {
            // The page's own label, so the account's passkey list names
            // it; the device title when the page sent none.
            created_on: addition
                .created_on
                .filter(|label| !label.trim().is_empty())
                .unwrap_or_else(crate::onboarding::device_title),
        },
    )
    .await?;
    customer_reply(&root.did().to_string())
}

/// The reply an added custodian answers with: the account it joined.
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
fn customer_reply(customer: &str) -> Result<wasm_bindgen::JsValue, String> {
    let answer = js_sys::Object::new();
    js_sys::Reflect::set(
        &answer,
        &wasm_bindgen::JsValue::from_str("customer"),
        &wasm_bindgen::JsValue::from_str(customer),
    )
    .map_err(|_| "the reply could not be built".to_string())?;
    Ok(answer.into())
}

/// The code a custody reply carries when the account already has a
/// recovery phrase. A phrase cannot be revoked, so a second one would
/// only add another way in beside the first.
#[cfg_attr(
    not(all(target_arch = "wasm32", target_os = "unknown")),
    allow(dead_code)
)]
pub(crate) const RECOVERY_PHRASE_EXISTS: &str = "RecoveryPhraseExists";

/// Seal the account the passkey holds under a recovery phrase, and make
/// the phrase a way in from any device ([`add_custodian`]).
///
/// Refused, before anything is opened or written, for an account that is
/// not active or already has a phrase.
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
async fn add_recovery_phrase(
    state: &AppState,
    holder: &tonk_identity::custodian::Custodian,
    phrase: &tonk_identity::custodian::Custodian,
    addition: tonk_worker_api::RecoveryPhraseAddition,
) -> Result<wasm_bindgen::JsValue, String> {
    use dialog_varsig::Principal as _;

    {
        let tonk = state.read().await;
        if !crate::router::customer::is_active(&tonk).await {
            return Err(account_not_active());
        }
        if crate::router::account_state::recovery_phrase(&tonk)
            .await
            .map_err(|error| format!("{error}"))?
            .is_some()
        {
            return Err(format!(
                "{RECOVERY_PHRASE_EXISTS}\u{1f}This account already has a recovery phrase, and it cannot be replaced."
            ));
        }
    }

    let account = holder
        .account()
        .load(addition.endpoint.clone())
        .perform(&tonk_identity::account::Crypto)
        .await
        .map_err(|error| refusal("the custody cell did not open", &error))?
        .ok_or_else(|| "that passkey has published no account".to_string())?;
    let root = account
        .signer()
        .await
        .map_err(|error| format!("the account signer did not derive: {error:#}"))?;
    if root.did().to_string() != addition.account_did {
        return Err("the asserted passkey unlocks a different account".to_string());
    }

    let sealed = phrase
        .account()
        .adopt(account.into_secret())
        .perform(&tonk_identity::account::Crypto)
        .await
        .map_err(|error| format!("the account did not seal under the phrase: {error:#}"))?;
    let tonk = state.read().await;
    add_custodian(&tonk, phrase, &sealed, AddedCustodian::Phrase).await?;
    customer_reply(&root.did().to_string())
}

/// The code a custody reply carries when the account is not active yet,
/// so the page can say to open the activation link first rather than
/// showing a generic failure.
#[cfg_attr(
    not(all(target_arch = "wasm32", target_os = "unknown")),
    allow(dead_code)
)]
pub(crate) const ACCOUNT_NOT_ACTIVE: &str = "AccountNotActive";

/// The refusal [`add_custodian`] answers for an account the access
/// service does not serve yet.
#[cfg_attr(
    not(all(target_arch = "wasm32", target_os = "unknown")),
    allow(dead_code)
)]
pub(crate) fn account_not_active() -> String {
    format!(
        "{ACCOUNT_NOT_ACTIVE}\u{1f}Activate your account first: open the link in the email we sent you."
    )
}

/// What a custodian added to an existing account is, for its row.
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
pub(crate) enum AddedCustodian {
    /// A second passkey, labelled with the device that added it.
    Passkey { created_on: String },
    /// The account's recovery phrase.
    Phrase,
}

/// Make `custodian` a way into the account from any device.
///
/// The account provisions the custody DID the custodian derives, under
/// the custody key's own consent, and the custody key then writes the
/// sealed account secret into that space's cell. That is what lets a
/// browser holding nothing but the custodian find the account: it
/// derives the same custody DID and resolves the cell. Only then is the
/// envelope recorded on profile main with the custodian's row.
///
/// Sign-up does not come here. Its first passkey's cell rides on
/// `/customer/enroll`, the one call a not-yet-activated customer is
/// served; everything added later goes through `/provider/add`, which is
/// why the account must be active. An inactive account is refused before
/// anything is provisioned, written or recorded, and nothing is queued:
/// a custodian that cannot reach the account from another device is
/// not added at all.
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
pub(crate) async fn add_custodian(
    tonk: &crate::worker::TonkState,
    custodian: &tonk_identity::custodian::Custodian,
    account: &tonk_identity::account::Account,
    kind: AddedCustodian,
) -> Result<(), String> {
    use dialog_varsig::Principal as _;

    if !crate::router::customer::is_active(tonk).await {
        return Err(account_not_active());
    }
    let custody = custodian
        .signer()
        .await
        .map_err(|error| format!("the custody signer did not derive: {error:#}"))?;
    let root = account
        .signer()
        .await
        .map_err(|error| format!("the account signer did not derive: {error:#}"))?;
    // One `/custody/add`: the service writes the cell and then
    // provisions the custody space, so a refusal or a failed write
    // leaves no half-added custodian behind. The consent is issued to
    // the account, which is what binds the write to it.
    let consent = tonk_identity::custody::sign_custody_consent(custody.clone(), &root.did())
        .await
        .map_err(|error| format!("the custody consent did not sign: {error:#}"))?;
    let sealed = account.envelope().encode();
    let recovery = tonk_identity::custody::sign_publish_invocation(
        custody.clone(),
        &sealed,
        None,
        dialog_ucan_core::time::timestamp::Timestamp::five_minutes_from_now(),
    )
    .await
    .map_err(|error| format!("the custody cell write did not sign: {error:#}"))?;
    crate::router::customer::add_custody(
        tonk,
        &tonk_identity::request::CustodyMaterial {
            custody: &custody.did(),
            consent: &consent,
            recovery: &recovery,
            sealed: &sealed,
        },
    )
    .await
    .map_err(|error| format!("the custodian was not added: {error}"))?;

    let created_at = (js_sys::Date::now() / 1000.0) as u64;
    match kind {
        AddedCustodian::Passkey { created_on } => {
            crate::router::customer::record_custody_cell(
                tonk,
                &custody.did().to_string(),
                &hex::encode(&sealed),
                Some(tonk_worker_api::PasskeyMetadata {
                    created_at,
                    created_on,
                }),
                &custodian
                    .credential_id()
                    .map(hex::encode)
                    .unwrap_or_default(),
                None,
            )
            .await
        }
        AddedCustodian::Phrase => {
            crate::router::customer::record_recovery_phrase(
                tonk,
                &custody.did(),
                &sealed,
                created_at,
            )
            .await
        }
    }
    .map_err(|error| format!("the new way in was not recorded: {error}"))
}

/// Open the account this passkey holds and link this browser to it.
///
/// The account comes back from its custody cell, so a device that has
/// only ever seen the passkey gets the account: that is what publishing
/// the cell at enrollment made possible.
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
async fn login(
    state: &AppState,
    source: Option<&ClientId>,
    custodian: &tonk_identity::custodian::Custodian,
    link: tonk_worker_api::DeviceLink,
) -> Result<wasm_bindgen::JsValue, String> {
    // The address the email lookup resolved, when one ran: the DID
    // document is the account's own word on where it syncs, and the
    // caller's endpoint is this browser's origin, which is only right
    // when both devices are on the same deployment.
    let endpoint = super::email_status::resolved_service().unwrap_or_else(|| link.endpoint.clone());
    let account = match custodian
        .account()
        .load(endpoint.clone())
        .perform(&tonk_identity::account::Crypto)
        .await
    {
        Ok(account) => account,
        Err(error) => {
            // Waiting on the email is the one refusal this handler can
            // outlast ITSELF: the person already touched their passkey,
            // so keep the imported derivation handles and finish the
            // login here when the gate flips, rather than asking for a
            // second ceremony because an inbox was slow. Best effort —
            // a worker restart drops the handles, and the page's poll
            // falls back to offering the tap.
            if matches!(
                tonk_identity::custody::denial_of(&error),
                Some(tonk_identity::custody::CustodyDenial::AwaitingActivation)
            ) {
                finish_login_once_served(
                    state.clone(),
                    custodian.clone(),
                    link.clone(),
                    endpoint.clone(),
                );
            }
            return Err(refusal("the custody cell did not open", &error));
        }
    };
    let account = account.ok_or_else(|| {
        "this passkey has published no account yet; create one on the browser that holds it"
            .to_string()
    })?;
    let profile_changed =
        complete_login(state, source, custodian, &link, &endpoint, account).await?;
    if profile_changed {
        reload_reply()
    } else {
        Ok(wasm_bindgen::JsValue::UNDEFINED)
    }
}

/// Retry the parked login until the gate serves it, then finish it.
///
/// The waiting page shows "awaiting confirmation" and polls the address
/// lookup; this loop is what makes the resume silent. Terminal answers
/// stop it — a refusal that is not the activation wait, or a cell that
/// opens to nothing — and so does the deadline: after that the page's
/// own fallback (one tap, fresh assertion) is the way back in.
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
fn finish_login_once_served(
    state: AppState,
    custodian: tonk_identity::custodian::Custodian,
    link: tonk_worker_api::DeviceLink,
    endpoint: String,
) {
    /// Between asks: fast enough that a confirmation feels answered.
    const EVERY: web_time::Duration = web_time::Duration::from_secs(4);
    /// Asks before giving up — roughly an hour of waiting.
    const ROUNDS: u32 = 900;

    wasm_bindgen_futures::spawn_local(async move {
        for _ in 0..ROUNDS {
            let _ = crate::r#async::sleep(EVERY).await;
            match custodian
                .account()
                .load(endpoint.clone())
                .perform(&tonk_identity::account::Crypto)
                .await
            {
                Ok(Some(account)) => {
                    match complete_login(
                        &state,
                        // The original ceremony already returned an
                        // activation wait, so it has no reply left to
                        // consume. Include every tab in any later profile
                        // change notification, including that origin tab.
                        None, &custodian, &link, &endpoint, account,
                    )
                    .await
                    {
                        Ok(_) => log!("custody: the parked login finished on activation"),
                        Err(error) => log!("custody: the parked login could not finish: {error}"),
                    }
                    return;
                }
                Ok(None) => {
                    log!("custody: the parked login found no published account; stopping");
                    return;
                }
                Err(error)
                    if matches!(
                        tonk_identity::custody::denial_of(&error),
                        Some(tonk_identity::custody::CustodyDenial::AwaitingActivation)
                    ) =>
                {
                    continue;
                }
                Err(error) => {
                    log!("custody: the parked login met a terminal refusal: {error:#}");
                    return;
                }
            }
        }
        log!("custody: the parked login outlasted its window; the page's tap resumes it");
    });
}

/// The half of a login that runs once the custody cell has opened:
/// link this device under the recovered root and record everything the
/// signed-in state reads.
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
async fn complete_login(
    state: &AppState,
    source: Option<&ClientId>,
    custodian: &tonk_identity::custodian::Custodian,
    link: &tonk_worker_api::DeviceLink,
    endpoint: &str,
    account: tonk_identity::account::Account,
) -> Result<bool, String> {
    use dialog_varsig::Principal as _;

    let dialog_credentials::Signer::Ed25519(root) = account
        .signer()
        .await
        .map_err(|error| format!("the account signer did not derive: {error:#}"))?;

    let tonk = super::profiles::for_account(state.clone(), &root.did(), source)
        .await
        .map_err(|error| format!("the account profile could not be selected: {error}"))?;
    log!(
        "custody: account profile disposition {:?}",
        tonk.disposition()
    );
    let profile_changed = tonk.disposition() != super::profiles::AccountProfileDisposition::Current;
    let signed_out = tonk.signed_out().map(str::to_owned);
    let device = tonk.profile.credential().signer().clone();
    let ceremony =
        tonk_identity::ceremony::link_device(root.clone(), device.did(), link.device_name.clone())
            .await
            .map_err(|error| format!("the device link did not sign: {error:#}"))?;

    let root_record = tonk_worker_api::SaveRootRequest {
        credential_id: custodian
            .credential_id()
            .map(hex::encode)
            .unwrap_or_default(),
        delegation_hex: ceremony.delegation_hex.clone(),
        passkey: None,
        encryption_key: Some(account.secret().did().to_string()),
    };
    crate::router::identity::persist_root(&tonk, root_record)
        .await
        .map_err(|error| format!("the account root was not recorded: {error}"))?;

    // Seeds an earlier release sealed to this account's encryption key in
    // tonk's own custody rows move into the custody tonk and dialog share
    // now, the one moment the account's secret is here to open them.
    // Best-effort: a seed that stays is picked up at the next login.
    match tonk
        .reactor
        .profile_repository()
        .branch(&tonk.active_branch)
        .acquire(&tonk.operator)
        .await
    {
        Ok(branch) => {
            match super::rotation::migrate_custody(&tonk, branch.handle(), account.secret()).await {
                Ok(moved) => {
                    for (subject, reason) in &moved.failures {
                        log!("custody: {subject} stayed in the old custody: {reason}");
                    }
                }
                Err(error) => log!("custody: the old custody was not read: {error}"),
            }
        }
        Err(error) => log!("custody: the old custody was not opened: {error}"),
    }

    // No request: the roster is DeviceLink facts on the account's own
    // branch, and the sweep describes this device's row from the root
    // that was just persisted. Posting the same link to a service was
    // keeping a second copy of a list that already syncs.
    //
    // Login is DONE here: custody is recovered, the account signer
    // derived, the device link signed, and the root persisted. Everything
    // above is local — none of it scales with how many spaces the account
    // has or how fast the network is.
    //
    // What follows does: attaching the provider, pulling the account
    // branch, and adopting spaces are all network work whose cost grows
    // with the account. Awaiting it here put that cost inside the page's
    // 30-second custody-handoff timeout, so a slow network or a large
    // account failed a login that had already succeeded — and a reload
    // then showed the account working, because it had.
    //
    // So the reply goes out now and the rest continues in the background.
    // The page must therefore tolerate an account whose replication is
    // still in flight; the Hub renders from directory rows that arrive
    // with the account branch, and a space reports `case:replicating`
    // while its content is on the way.
    let deferred = state.clone();
    let provider = link.provider.clone();
    let root_did = root.did().to_string();
    let credential_id = custodian
        .credential_id()
        .map(hex::encode)
        .unwrap_or_default();
    let delegation_hex = ceremony.delegation_hex.clone();
    let endpoint = endpoint.to_owned();
    let account_entity = {
        use tonk_schema::prelude::DidExt as _;
        root.did().this()
    };
    // Say what is happening BEFORE the reply goes out, so the Hub the
    // page renders next already knows the account is on its way rather
    // than showing an empty stack under a "link an account" door.
    stamp_account_linking(&tonk, account_entity.clone(), true).await;
    // Release the caller's read guard before the background task takes
    // its own. Reads share, but a writer queued between the two would
    // block behind this one while the task waits behind the writer.
    drop(tonk);
    wasm_bindgen_futures::spawn_local(async move {
        // Re-acquire rather than carrying the caller's guard: the read
        // lock must not be held across this work, and the profile the
        // login just selected is the one a fresh read sees.
        let deferred = deferred.read().await;
        if let Err(error) = link_account(
            &deferred,
            &provider,
            &root_did,
            &credential_id,
            &delegation_hex,
            &endpoint,
            false,
        )
        .await
        {
            log!("login: the account link did not attach: {error}");
            stamp_account_linking(&deferred, account_entity, false).await;
            return;
        }
        if let Err(error) = crate::router::account::finish_link(&deferred).await {
            log!("login: the account link did not finish: {error}");
        }
        // What was made while signed out joins the account signed back in to.
        if let Some(signed_out) = &signed_out {
            crate::router::rotation::carry_from(&deferred, signed_out).await;
        }
        stamp_account_linking(&deferred, account_entity, false).await;
        // The page has what it needs; the push follows now rather than
        // holding the "linking" marker until the last PUT lands.
        if let Err(error) = crate::router::account_state::push_account_main(&deferred).await {
            log!("login: the push behind the link did not land: {error}");
        }
    });
    Ok(profile_changed)
}

/// Assert or clear the "linking this account" marker on profile main.
///
/// Overlay: the window it describes is temporary, and a worker that dies
/// mid-link should leave nothing behind. Cleared by dropping the
/// entity's overlay facts rather than retracting — an overlay retract
/// records a tombstone beside the assertion instead of removing it, so
/// the marker would still read back.
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
async fn stamp_account_linking(
    tonk: &crate::worker::TonkState,
    account: dialog_corpus::Entity,
    linking: bool,
) {
    let main = match tonk
        .reactor
        .profile_repository()
        .branch(&tonk.active_branch)
        .acquire(&tonk.operator)
        .await
    {
        Ok(main) => main,
        Err(error) => {
            log!("account linking stamp: open profile main: {error}");
            return;
        }
    };
    if linking {
        main.state
            .assert_overlay(tonk_schema::AccountLinking::new(account));
    } else {
        main.state
            .retain_overlay_entities(|overlaid| overlaid != &account);
    }
    tonk.reactor
        .schedule_poll(std::sync::Arc::clone(&main.state));
    tonk.reactor.run_scheduled_polls(&tonk.operator).await;
}

/// Seal a fresh account secret under this custodian.
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
async fn open(
    custodian: &tonk_identity::custodian::Custodian,
) -> Result<tonk_identity::account::Account, String> {
    custodian
        .account()
        .create()
        .perform(&tonk_identity::account::Crypto)
        .await
        .map_err(|error| format!("the account did not seal under this passkey: {error:#}"))
}

/// The account this browser already sealed under `custodian`, when it
/// did: the recorded envelope, reopened. `None` means no enrollment ever
/// ran here, which is the one state where minting a fresh secret is
/// safe. An envelope that is present but will not open is an error, not
/// a `None` — falling through to creation there would enroll a second
/// account over the recovery of the first.
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
async fn recorded_account(
    state: &AppState,
    custodian: &tonk_identity::custodian::Custodian,
) -> Result<Option<tonk_identity::account::Account>, String> {
    use dialog_query::{Output as _, Query, Term};
    use dialog_varsig::Principal as _;
    use tonk_schema::prelude::DidExt as _;

    let custody = custodian
        .signer()
        .await
        .map_err(|error| format!("the custody signer did not derive: {error:#}"))?
        .did();

    let tonk = state.read().await;
    let Ok(branch) = tonk
        .reactor
        .profile_repository()
        .branch(&tonk.active_branch)
        .acquire(&tonk.operator)
        .await
    else {
        // No branch yet is a fresh browser: nothing recorded.
        return Ok(None);
    };
    let rows: Vec<tonk_schema::SecretMessage> = branch
        .handle()
        .query()
        .select(Query::<tonk_schema::SecretMessage> {
            this: Term::var("this"),
            to: Term::from(tonk_schema::domain::custody::To(custody.this())),
            message: Term::var("message"),
            from: Term::var("from"),
        })
        .perform(&tonk.operator)
        .try_vec()
        .await
        .map_err(|error| format!("the recorded envelopes did not read: {error:?}"))?;
    let Some(row) = rows.into_iter().next() else {
        return Ok(None);
    };

    let envelope = tonk_identity::envelope::Envelope::decode(&row.message.0)
        .map_err(|error| format!("the recorded envelope did not decode: {error:#}"))?;
    let account = custodian
        .account()
        .import(envelope)
        .perform(&tonk_identity::account::Crypto)
        .await
        .map_err(|error| format!("the recorded envelope did not open: {error:#}"))?;
    Ok(Some(account))
}

/// Mint the custody set this account needs and register it as a
/// customer.
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
async fn enroll(
    tonk: &crate::worker::TonkState,
    custodian: &tonk_identity::custodian::Custodian,
    account: &tonk_identity::account::Account,
    email: Option<String>,
    // Present only when this enrollment created the passkey: the label
    // comes from the browser that ran `credentials.create()`, and a
    // re-enrollment or an added passkey carries none.
    created_on: Option<String>,
) -> Result<wasm_bindgen::JsValue, String> {
    use wasm_bindgen::JsValue;

    let material = custody_material(custodian, account).await?;
    let origin = crate::router::customer::service_origin().map_err(|error| format!("{error}"))?;
    let email = email.filter(|value| !value.trim().is_empty());

    // The envelope, as a fact, before it is sent anywhere. The vault
    // copy bootstraps a brand-new browser, but it is written at
    // enrollment and served only once a customer activates — so a
    // device that enrolls and restarts before the emailed link is
    // clicked would otherwise have nothing to reopen its own account
    // with. Recorded first for the same reason enrollment writes the
    // cell before the customer row: what cannot be recovered must not
    // depend on the step after it succeeding.
    let passkey = created_on.map(|created_on| tonk_worker_api::PasskeyMetadata {
        created_at: (js_sys::Date::now() / 1000.0) as u64,
        created_on,
    });
    crate::router::customer::record_custody_cell(
        tonk,
        &material.custody.to_string(),
        &hex::encode(&material.sealed),
        passkey,
        &custodian
            .credential_id()
            .map(hex::encode)
            .unwrap_or_default(),
        email.as_deref(),
    )
    .await
    .map_err(|error| format!("the custody cell was not recorded: {error}"))?;

    let receipt =
        crate::router::customer::enroll_customer(tonk, &origin, email, &material.borrow())
            .await
            .map_err(|error| format!("{error}"))?;

    let answer = js_sys::Object::new();
    let _ = js_sys::Reflect::set(
        &answer,
        &JsValue::from_str("customer"),
        &JsValue::from_str(&receipt.customer.to_string()),
    );
    Ok(answer.into())
}

/// The custody set every enrollment presents: the space's consent to
/// being provisioned, and the pre-signed write of its sealed cell.
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
async fn custody_material(
    custodian: &tonk_identity::custodian::Custodian,
    account: &tonk_identity::account::Account,
) -> Result<tonk_identity::request::OwnedCustodyMaterial, String> {
    use dialog_varsig::Principal as _;

    let custody = custodian
        .signer()
        .await
        .map_err(|error| format!("the custody signer did not derive: {error:#}"))?;
    let root = account
        .signer()
        .await
        .map_err(|error| format!("the account signer did not derive: {error:#}"))?;

    let sealed = account.envelope().encode();
    let consent = tonk_identity::custody::sign_custody_consent(custody.clone(), &root.did())
        .await
        .map_err(|error| format!("the custody consent did not sign: {error:#}"))?;
    let recovery =
        tonk_identity::custody::sign_deferred_publish_invocation(custody.clone(), &sealed)
            .await
            .map_err(|error| format!("the cell write did not sign: {error:#}"))?;

    Ok(tonk_identity::request::OwnedCustodyMaterial {
        custody: custody.did(),
        consent,
        recovery,
        sealed,
    })
}

/// Create an account this passkey holds, record it, and enroll it.
///
/// Everything the page's `createAccount` ceremony did, minus the part
/// that had to be there: the passkey assertion. The account secret is
/// generated here and never leaves, so the browser holds no key
/// material at any point in a signup.
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
async fn create(
    state: &AppState,
    source: Option<&ClientId>,
    custodian: &tonk_identity::custodian::Custodian,
    creation: tonk_worker_api::AccountCreation,
) -> Result<wasm_bindgen::JsValue, String> {
    use dialog_varsig::Principal as _;

    use tonk_schema::{AccountDisplayName, prelude::DidExt as _};

    let display_name = creation.display_name.as_deref().map(str::trim);
    if display_name.is_some_and(str::is_empty) {
        return Err("Enter a display name to continue.".to_string());
    }

    let account = open(custodian).await?;
    let root = account
        .signer()
        .await
        .map_err(|error| format!("the account signer did not derive: {error:#}"))?;
    // The account secret derives Ed25519, and the account request is
    // signed with the concrete key.
    let dialog_credentials::Signer::Ed25519(root) = root;

    let account_did = root.did();
    let tonk = super::profiles::for_account(state.clone(), &account_did, source)
        .await
        .map_err(|error| format!("the account profile could not be selected: {error}"))?;
    log!(
        "custody: account profile disposition {:?}",
        tonk.disposition()
    );
    let profile_changed = tonk.disposition() != super::profiles::AccountProfileDisposition::Current;
    let device = tonk.profile.credential().signer().clone();
    let device_did = device.did();

    let ceremony = tonk_identity::ceremony::create_custody_request(
        root,
        tonk_identity::ceremony::AccountRequest {
            credential_id: custodian
                .credential_id()
                .map(hex::encode)
                .unwrap_or_default(),
            device_did,
            email: creation.email.clone(),
            device_name: creation.device_name,
            remote: creation.remote.clone(),
            created_on: creation.created_on.clone(),
            encryption_key: account.secret().did().to_string(),
        },
    )
    .await
    .map_err(|error| format!("the account request did not sign: {error:#}"))?;

    // The root record first: it is what every later custody operation
    // resolves the passkey through, and an account created without one
    // is unreachable from a second device.
    let root_record =
        tonk_worker_api::SaveRootRequest {
            credential_id: ceremony.root.credential_id.clone(),
            delegation_hex: ceremony.root.delegation_hex.clone(),
            passkey: ceremony.root.passkey.as_ref().map(|passkey| {
                tonk_worker_api::PasskeyMetadata {
                    created_at: passkey.created_at,
                    created_on: passkey.created_on.clone(),
                }
            }),
            encryption_key: ceremony.root.encryption_key.clone(),
        };
    crate::router::identity::persist_root(&tonk, root_record)
        .await
        .map_err(|error| format!("the account root was not recorded: {error}"))?;

    // No account-service request: what it did was claim the address in
    // a table of its own, and enrollment claims the same address in the
    // customer row it already writes — one authority instead of two,
    // and the duplicate refused a second signup for an address the
    // access service had never heard of.
    //
    // The link: until it is written this profile has no account, and
    // everything downstream — enrollment included — reports one as
    // missing.
    link_account(
        &tonk,
        &creation.provider,
        &ceremony.root.root_did,
        &ceremony.root.credential_id,
        &ceremony.root.delegation_hex,
        &creation.remote,
        true,
    )
    .await?;

    // This ceremony created the root, so its initial name can be authored
    // before the remote is available. Ordinary renames still require hydrated
    // account state. Like the custody records below, this fact lives on profile
    // main and is published/converged by the first successful activation sweep.
    // Commit before enrollment can send the verification email.
    if let Some(name) = display_name {
        tonk.reactor
            .profile_repository()
            .branch(&tonk.active_branch)
            .transaction()
            .assert(AccountDisplayName::new(account_did.this(), name.to_owned()))
            .commit()
            .perform(&tonk.operator)
            .await
            .map_err(|error| format!("the initial display name was not recorded: {error}"))?;
    }

    let answer = enroll(
        &tonk,
        custodian,
        &account,
        Some(creation.email),
        creation.created_on,
    )
    .await?;
    if profile_changed {
        js_sys::Reflect::set(
            &answer,
            &wasm_bindgen::JsValue::from_str("reload"),
            &wasm_bindgen::JsValue::TRUE,
        )
        .map_err(|_| "the reload reply could not be built".to_string())?;
    }
    Ok(answer)
}

/// Record the account the service just accepted, so this profile has
/// one.
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
#[allow(clippy::too_many_arguments)]
async fn link_account(
    tonk: &crate::worker::TonkState,
    provider: &str,
    root_did: &str,
    credential_id: &str,
    delegation_hex: &str,
    remote: &str,
    initialize_name: bool,
) -> Result<(), String> {
    let request = tonk_worker_api::AccountLinkRequest {
        provider: provider.to_string(),
        root_did: root_did.to_string(),
        credential_id: credential_id.to_string(),
        delegation_hex: delegation_hex.to_string(),
        remote: remote.to_string(),
        initialize_name,
    };
    crate::router::account::persist_link(tonk, &request)
        .await
        .map_err(|error| format!("the account link was not saved: {error}"))
}

/// Rebuild the custodian from the two posted PRF byte arrays.
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
async fn custodian_from(
    data: &wasm_bindgen::JsValue,
) -> Result<tonk_identity::custodian::Custodian, String> {
    // A sign-in with a recovery phrase carries the words in place of a
    // passkey's handles. Anything that adds a phrase carries both, and
    // the passkey is the primary: it is what opens the account.
    let has_key = js_sys::Reflect::has(data, &wasm_bindgen::JsValue::from_str("key"))
        .map_err(|_| "the handoff could not inspect key".to_string())?;
    if !has_key && let Some(phrase) = phrase_custodian(data).await? {
        return Ok(phrase);
    }
    custodian_named(data, "")
        .await?
        .ok_or_else(|| "the handoff carried no primary custodian".to_string())
}

/// The custodian a recovery phrase in the handoff derives, or `None`
/// when the handoff carries none.
///
/// The page posts the phrase's 16 bytes as a `Uint8Array`, never the
/// words, and the array is cleared as soon as it is copied, as the PRF
/// arrays are.
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
async fn phrase_custodian(
    data: &wasm_bindgen::JsValue,
) -> Result<Option<tonk_identity::custodian::Custodian>, String> {
    use tonk_identity::phrase::{PHRASE_ENTROPY, RecoveryPhrase};
    use wasm_bindgen::{JsCast, JsValue};
    use zeroize::Zeroizing;

    let field = JsValue::from_str("phrase");
    if !js_sys::Reflect::has(data, &field).map_err(|_| "the handoff could not inspect phrase")? {
        return Ok(None);
    }
    let array = js_sys::Reflect::get(data, &field)
        .map_err(|_| "the handoff could not read phrase".to_string())?
        .dyn_into::<js_sys::Uint8Array>()
        .map_err(|_| "the handoff carried a non-Uint8Array phrase".to_string())?;
    let length = array.length();
    if length as usize != PHRASE_ENTROPY {
        array.fill(0, 0, length);
        return Err(format!(
            "the handoff carried a phrase of {length} bytes; expected {PHRASE_ENTROPY}"
        ));
    }
    let mut entropy = Zeroizing::new([0u8; PHRASE_ENTROPY]);
    array.copy_to(entropy.as_mut());
    array.fill(0, 0, length);
    RecoveryPhrase::from_entropy(entropy)
        .custodian()
        .await
        .map(Some)
        .map_err(|error| format!("the recovery phrase did not derive its custodian: {error:#}"))
}

/// A custodian from one posted byte pair, by field prefix: `""` for the
/// primary, `"holder"` for the second one an addition carries.
///
/// Absence is valid only for an entirely absent optional holder. Any
/// partial set is an error. Typed arrays are cleared immediately after
/// copying into zeroizing Rust storage, including wrong-length arrays.
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
async fn custodian_named(
    data: &wasm_bindgen::JsValue,
    prefix: &str,
) -> Result<Option<tonk_identity::custodian::Custodian>, String> {
    use wasm_bindgen::{JsCast, JsValue};
    use zeroize::Zeroizing;

    // `key` / `kek` / `credentialId` for the primary set; `holderKey`
    // and friends for the second one an addition carries.
    let field = |name: &str| -> String {
        if prefix.is_empty() {
            name.to_string()
        } else {
            format!("{prefix}{}{}", &name[..1].to_uppercase(), &name[1..])
        }
    };
    let credential_field = field("credentialId");
    let key_field = field("key");
    let kek_field = field("kek");
    let fields = [&credential_field, &key_field, &kek_field];
    let present = fields
        .iter()
        .map(|name| {
            js_sys::Reflect::has(data, &JsValue::from_str(name))
                .map_err(|_| format!("the handoff could not inspect {name}"))
        })
        .collect::<Result<Vec<_>, _>>()?;
    if !prefix.is_empty() && present.iter().all(|present| !present) {
        return Ok(None);
    }

    let value = |name: &str, is_present: bool| -> Result<JsValue, String> {
        if !is_present {
            return Err(format!("the handoff carried no {name}"));
        }
        js_sys::Reflect::get(data, &JsValue::from_str(name))
            .map_err(|_| format!("the handoff could not read {name}"))
    };

    let credential_id = value(&credential_field, present[0]).and_then(|value| {
        let encoded = value
            .as_string()
            .filter(|value| !value.is_empty())
            .ok_or_else(|| format!("the handoff carried an invalid {credential_field}"))?;
        let decoded = hex::decode(encoded)
            .map_err(|_| format!("the handoff carried an invalid {credential_field}"))?;
        if decoded.is_empty() {
            return Err(format!("the handoff carried an invalid {credential_field}"));
        }
        Ok(decoded)
    });
    let take_prf = |name: &str, is_present: bool| -> Result<Zeroizing<[u8; 32]>, String> {
        let value = value(name, is_present)?;
        let array = value
            .dyn_into::<js_sys::Uint8Array>()
            .map_err(|_| format!("the handoff carried a non-Uint8Array {name}"))?;
        let length = array.length();
        if length != 32 {
            array.fill(0, 0, length);
            return Err(format!(
                "the handoff carried a {name} with length {length}; expected 32"
            ));
        }
        let mut bytes = Zeroizing::new([0u8; 32]);
        array.copy_to(bytes.as_mut());
        array.fill(0, 0, length);
        Ok(bytes)
    };

    // Evaluate both byte fields before returning any validation error so
    // every typed array that reached the worker is cleared.
    let key = take_prf(&key_field, present[1]);
    let kek = take_prf(&kek_field, present[2]);
    let credential_id = credential_id?;
    let key = key?;
    let kek = kek?;
    let custodian = tonk_identity::webcrypto_kek::Custodian::adopt(credential_id, &key, &kek)
        .await
        .map_err(|_| "the worker could not import the custody derivation handles".to_string())?;
    Ok(Some(tonk_identity::custodian::Custodian::Passkey(
        custodian,
    )))
}

#[cfg(all(test, target_arch = "wasm32", target_os = "unknown"))]
mod tests {
    use super::*;
    use crate::router::tests::test_state;
    use std::sync::Arc;
    use wasm_bindgen_test::wasm_bindgen_test_configure;
    wasm_bindgen_test_configure!(run_in_service_worker);

    /// The handoff is recognised before anything parses it, because its
    /// PRF values are typed arrays and must not pass through JSON.
    #[dialog_common::test]
    fn it_recognises_a_custody_handoff_on_the_raw_value() {
        use wasm_bindgen::JsValue;

        let envelope = js_sys::Object::new();
        js_sys::Reflect::set(&envelope, &"type".into(), &"custody".into()).unwrap();
        assert!(is_custody_envelope(&envelope.into()));

        let other = js_sys::Object::new();
        js_sys::Reflect::set(&other, &"type".into(), &"hello".into()).unwrap();
        assert!(!is_custody_envelope(&other.into()));

        assert!(!is_custody_envelope(&JsValue::UNDEFINED));
    }

    /// The two posted PRF arrays rebuild the same custodian as direct
    /// import and open the same byte-path envelope.
    #[dialog_common::test]
    async fn it_rebuilds_the_custodian_from_posted_prf_bytes() {
        let reference =
            tonk_identity::webcrypto_kek::Custodian::adopt(vec![7], &[11u8; 32], &[22u8; 32])
                .await
                .expect("handles import");

        let envelope = js_sys::Object::new();
        js_sys::Reflect::set(&envelope, &"type".into(), &"custody".into()).unwrap();
        js_sys::Reflect::set(&envelope, &"credentialId".into(), &"07".into()).unwrap();
        let key = js_sys::Uint8Array::from(&[11u8; 32][..]);
        let kek = js_sys::Uint8Array::from(&[22u8; 32][..]);
        js_sys::Reflect::set(&envelope, &"key".into(), &key).unwrap();
        js_sys::Reflect::set(&envelope, &"kek".into(), &kek).unwrap();
        let envelope: wasm_bindgen::JsValue = envelope.into();

        let rebuilt = custodian_from(&envelope)
            .await
            .expect("the handoff rebuilds a custodian");
        // The custody space it names is what a recovering device
        // resolves against, so a drift here strands the account.
        use dialog_varsig::Principal as _;
        assert_eq!(
            rebuilt.signer().await.unwrap().did(),
            reference.signer().await.unwrap().did(),
        );

        let secret = zeroize::Zeroizing::new([42u8; 32]);
        let sealed = tonk_identity::envelope::custody_kek(&[22u8; 32])
            .seal_seed(&secret, tonk_identity::envelope::KekMethod::Passkey)
            .expect("the byte path seals");
        let opener = rebuilt.opener().await.expect("the opener derives");
        let opened = tonk_identity::webcrypto_kek::open_seed(&opener, &sealed)
            .await
            .expect("the imported handle opens the byte-path envelope");
        assert_eq!(&*opened, &*secret);
        assert_eq!(key.to_vec(), [0u8; 32]);
        assert_eq!(kek.to_vec(), [0u8; 32]);
    }

    /// Invalid and partial envelopes fail explicitly before custody work
    /// can run, while every typed array they carried is cleared.
    #[dialog_common::test]
    async fn it_rejects_invalid_custody_byte_envelopes() {
        fn base() -> js_sys::Object {
            let envelope = js_sys::Object::new();
            js_sys::Reflect::set(&envelope, &"credentialId".into(), &"07".into()).unwrap();
            js_sys::Reflect::set(
                &envelope,
                &"key".into(),
                &js_sys::Uint8Array::from(&[11u8; 32][..]),
            )
            .unwrap();
            js_sys::Reflect::set(
                &envelope,
                &"kek".into(),
                &js_sys::Uint8Array::from(&[22u8; 32][..]),
            )
            .unwrap();
            envelope
        }

        let missing = js_sys::Object::new();
        js_sys::Reflect::set(&missing, &"credentialId".into(), &"07".into()).unwrap();
        js_sys::Reflect::set(
            &missing,
            &"key".into(),
            &js_sys::Uint8Array::from(&[11u8; 32][..]),
        )
        .unwrap();
        assert!(custodian_from(&missing.into()).await.is_err());

        let non_array = base();
        js_sys::Reflect::set(&non_array, &"key".into(), &"not bytes".into()).unwrap();
        assert!(custodian_from(&non_array.into()).await.is_err());

        for length in [31, 33] {
            let wrong_length = base();
            let key = js_sys::Uint8Array::new_with_length(length);
            key.fill(9, 0, length);
            js_sys::Reflect::set(&wrong_length, &"key".into(), &key).unwrap();
            let error = custodian_from(&wrong_length.into())
                .await
                .err()
                .expect("wrong-length PRF bytes must be refused");
            assert!(error.contains("expected 32"), "{error}");
            assert_eq!(key.to_vec(), vec![0; length as usize]);
        }

        let malformed_id = base();
        js_sys::Reflect::set(&malformed_id, &"credentialId".into(), &"zz".into()).unwrap();
        assert!(custodian_from(&malformed_id.into()).await.is_err());

        let partial_holder = base();
        js_sys::Reflect::set(
            &partial_holder,
            &"holderKey".into(),
            &js_sys::Uint8Array::from(&[3u8; 32][..]),
        )
        .unwrap();
        assert!(
            custodian_named(&partial_holder.into(), "holder")
                .await
                .is_err()
        );
    }

    /// Add-passkey carries a complete, independent holder byte pair.
    #[dialog_common::test]
    async fn it_rebuilds_distinct_added_and_holder_custodians() {
        let envelope = js_sys::Object::new();
        for (name, value) in [("credentialId", "07"), ("holderCredentialId", "08")] {
            js_sys::Reflect::set(&envelope, &name.into(), &value.into()).unwrap();
        }
        for (name, byte) in [
            ("key", 11),
            ("kek", 22),
            ("holderKey", 33),
            ("holderKek", 44),
        ] {
            js_sys::Reflect::set(
                &envelope,
                &name.into(),
                &js_sys::Uint8Array::from(&[byte; 32][..]),
            )
            .unwrap();
        }
        let envelope: wasm_bindgen::JsValue = envelope.into();
        let added = custodian_from(&envelope).await.expect("added custodian");
        let holder = custodian_named(&envelope, "holder")
            .await
            .expect("valid holder")
            .expect("holder present");
        use dialog_varsig::Principal as _;
        let added_did = added.signer().await.unwrap().did();
        let holder_did = holder.signer().await.unwrap().did();
        assert_ne!(added_did, holder_did);
        assert_eq!(
            added_did,
            tonk_identity::envelope::custody_signer(&[11u8; 32])
                .await
                .unwrap()
                .did()
        );
        assert_eq!(
            holder_did,
            tonk_identity::envelope::custody_signer(&[33u8; 32])
                .await
                .unwrap()
                .did()
        );
    }

    /// Minting the custody material records the envelope as a fact
    /// before anything is sent, so the account survives a restart that
    /// happens before activation.
    #[dialog_common::test]
    async fn it_records_the_envelope_as_a_fact_when_it_mints_one() {
        use dialog_query::{Output as _, Query, Term};

        let state = Arc::new(crate::StateLock::new(test_state().await));
        let custodian = tonk_identity::custodian::Custodian::Passkey(
            tonk_identity::webcrypto_kek::Custodian::adopt(vec![3], &[13u8; 32], &[23u8; 32])
                .await
                .expect("handles import"),
        );
        let account = open(&custodian).await.expect("an account seals");
        let material = custody_material(&custodian, &account)
            .await
            .expect("the custody set mints");

        {
            let tonk = state.read().await;
            crate::router::customer::record_custody_cell(
                &tonk,
                &material.custody.to_string(),
                &hex::encode(&material.sealed),
                None,
                "",
                None,
            )
            .await
            .expect("the envelope records");
        }

        let tonk = state.read().await;
        let branch = tonk
            .reactor
            .profile_repository()
            .branch(&tonk.active_branch)
            .acquire(&tonk.operator)
            .await
            .expect("profile main acquires");
        let rows: Vec<tonk_schema::SecretMessage> = branch
            .handle()
            .query()
            .select(Query::<tonk_schema::SecretMessage> {
                this: Term::var("this"),
                to: Term::var("to"),
                message: Term::var("message"),
                from: Term::var("from"),
            })
            .perform(&tonk.operator)
            .try_vec()
            .await
            .expect("the branch answers");

        assert_eq!(rows.len(), 1, "one row per passkey");
        assert_eq!(
            rows[0].message.0, material.sealed,
            "the row carries the sealed envelope, not a reference to one"
        );
    }

    /// Every sealed envelope recorded on profile main.
    async fn recorded_envelopes(tonk: &crate::worker::TonkState) -> usize {
        use dialog_query::{Output as _, Query, Term};
        let branch = tonk
            .reactor
            .profile_repository()
            .branch(&tonk.active_branch)
            .acquire(&tonk.operator)
            .await
            .expect("profile main acquires");
        let rows: Vec<tonk_schema::SecretMessage> = branch
            .handle()
            .query()
            .select(Query::<tonk_schema::SecretMessage> {
                this: Term::var("this"),
                to: Term::var("to"),
                message: Term::var("message"),
                from: Term::var("from"),
            })
            .perform(&tonk.operator)
            .try_vec()
            .await
            .expect("the branch answers");
        rows.len()
    }

    async fn phrase_custodian(byte: u8) -> tonk_identity::custodian::Custodian {
        tonk_identity::phrase::RecoveryPhrase::from_entropy(zeroize::Zeroizing::new([byte; 16]))
            .custodian()
            .await
            .expect("the phrase derives a custodian")
    }

    async fn holder() -> tonk_identity::custodian::Custodian {
        tonk_identity::custodian::Custodian::Passkey(
            tonk_identity::webcrypto_kek::Custodian::adopt(vec![4], &[14u8; 32], &[24u8; 32])
                .await
                .expect("handles import"),
        )
    }

    fn addition() -> tonk_worker_api::RecoveryPhraseAddition {
        tonk_worker_api::RecoveryPhraseAddition {
            account_did: "did:key:z6MkhaXgBZDvotDkL5257faiztiGiC2QtKLGpbnnEGta2doK".into(),
            endpoint: "https://example.test/ucan/".into(),
        }
    }

    /// An account that has not opened its activation link cannot set up
    /// a recovery phrase: the custody space could not be provisioned, so
    /// the phrase would open the account nowhere but here. Refused with
    /// the code the page words, and nothing is recorded.
    #[wasm_bindgen_test::wasm_bindgen_test]
    async fn it_refuses_a_recovery_phrase_for_an_unactivated_account() {
        let state = Arc::new(crate::StateLock::new(test_state().await));
        {
            let tonk = state.read().await;
            crate::router::customer::record_test_customer(
                &tonk,
                tonk_account::customer::CustomerStatus::Registered,
            )
            .await
            .expect("the customer records");
        }

        let refused = add_recovery_phrase(
            &state,
            &holder().await,
            &phrase_custodian(1).await,
            addition(),
        )
        .await
        .expect_err("an unactivated account is refused");
        assert!(
            matches!(split_refusal(&refused), (Some(ACCOUNT_NOT_ACTIVE), _)),
            "{refused}"
        );

        let tonk = state.read().await;
        assert_eq!(
            recorded_envelopes(&tonk).await,
            0,
            "nothing was sealed or recorded"
        );
        assert!(matches!(
            crate::router::account_state::recovery_phrase(&tonk).await,
            Ok(None)
        ));
    }

    /// A phrase cannot be revoked, so an account that has one is refused
    /// a second, and the refusal writes nothing beside the first.
    #[wasm_bindgen_test::wasm_bindgen_test]
    async fn it_refuses_a_second_recovery_phrase() {
        use dialog_varsig::Principal as _;

        let state = Arc::new(crate::StateLock::new(test_state().await));
        let first = phrase_custodian(2)
            .await
            .signer()
            .await
            .expect("a signer")
            .did();
        {
            let tonk = state.read().await;
            crate::router::customer::record_test_customer(
                &tonk,
                tonk_account::customer::CustomerStatus::Active,
            )
            .await
            .expect("the customer records");
            crate::router::customer::record_recovery_phrase(&tonk, &first, b"sealed", 7)
                .await
                .expect("the first phrase records");
        }

        let refused = add_recovery_phrase(
            &state,
            &holder().await,
            &phrase_custodian(3).await,
            addition(),
        )
        .await
        .expect_err("a second phrase is refused");
        assert!(
            matches!(split_refusal(&refused), (Some(RECOVERY_PHRASE_EXISTS), _)),
            "{refused}"
        );

        let tonk = state.read().await;
        assert_eq!(
            recorded_envelopes(&tonk).await,
            1,
            "only the first phrase's envelope"
        );
        assert!(matches!(
            crate::router::account_state::recovery_phrase(&tonk).await,
            Ok(Some(7))
        ));
    }

    /// The command refuses both before the passkey is asked for: the
    /// person is never shown a passkey prompt for a setup that cannot
    /// finish.
    #[wasm_bindgen_test::wasm_bindgen_test]
    async fn the_command_refuses_before_asking_for_the_passkey() {
        use dialog_varsig::Principal as _;

        let state = test_state().await;
        crate::router::customer::record_test_customer(
            &state,
            tonk_account::customer::CustomerStatus::Registered,
        )
        .await
        .expect("the customer records");
        assert_eq!(
            crate::router::ceremony::recovery_phrase_refusal(&state).await,
            Some(crate::router::ceremony::ACTIVATE_FIRST)
        );

        crate::router::customer::record_test_customer(
            &state,
            tonk_account::customer::CustomerStatus::Active,
        )
        .await
        .expect("the customer records");
        assert_eq!(
            crate::router::ceremony::recovery_phrase_refusal(&state).await,
            None,
            "an active account with no phrase may set one up"
        );

        let first = phrase_custodian(4)
            .await
            .signer()
            .await
            .expect("a signer")
            .did();
        crate::router::customer::record_recovery_phrase(&state, &first, b"sealed", 9)
            .await
            .expect("a phrase records");
        assert!(matches!(
            crate::router::ceremony::recovery_phrase_refusal(&state).await,
            Some(reason) if reason.contains("already has a recovery phrase")
        ));
    }
}
