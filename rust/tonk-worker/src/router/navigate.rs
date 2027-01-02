//! Redirecting the page that asked — the worker side of a navigation.
//!
//! A command handler whose effect is a page capability (loading a new
//! location) can't perform it itself: the service worker has no
//! `window`, and a transient command never lands in a branch a
//! subscription could observe. The only channel back to the page that
//! asked is a `postMessage` to its originating client; the page's
//! `<tonk-host>` listens for `navigate` messages and assigns
//! `window.location`. Used by the join handler (redirect into the
//! joined space) and the create handler (drop the creator into the
//! fresh space).

use tonk_common::log;

/// Post a `{ type: "navigate", href }` message to the originating client so
/// it redirects there.
///
/// No-ops (with a log) when the client is unknown or its handle can't be
/// resolved — the triggering command still succeeded; only the convenience
/// redirect is lost, and the user can navigate from the Hub.
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
pub(crate) fn notify_navigate(client: Option<&crate::router::ClientId>, href: &str) {
    post_navigate(client, href, Navigation::Push);
}

/// [`notify_navigate`] as a fresh load that replaces the page's current
/// history entry (`{ type: "navigate", href, replace: true }`), rather than
/// a client-side route change.
///
/// For a command that switched the page's profile: a document bound to the
/// profile it started on is refused until it loads again, so a route change
/// would leave it showing errors. Replacing the entry also keeps the
/// address it came from out of the history.
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
pub(crate) fn notify_replace(client: Option<&crate::router::ClientId>, href: &str) {
    post_navigate(client, href, Navigation::Load);
}

/// [`notify_replace`] without the load: `href` takes the place of the
/// page's current history entry and the page re-routes to it where it is
/// (`{ type: "navigate", href, replace: true, reload: false }`).
///
/// For a page whose views follow the change live but whose address must
/// not stay reachable with Back: a ticket link's, which carries its seed.
/// A page from before this message existed reads only `replace` and loads
/// `href` afresh, as [`notify_replace`] does.
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
pub(crate) fn notify_replace_route(client: Option<&crate::router::ClientId>, href: &str) {
    post_navigate(client, href, Navigation::Route);
}

/// How a navigate message moves the page.
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
#[derive(Clone, Copy, PartialEq, Eq)]
enum Navigation {
    /// A client-side route change, pushing a history entry.
    Push,
    /// A fresh load in place of the current history entry.
    Load,
    /// A client-side route change in place of the current history entry.
    Route,
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
fn post_navigate(client: Option<&crate::router::ClientId>, href: &str, navigation: Navigation) {
    use wasm_bindgen::{JsCast, JsValue};
    use wasm_bindgen_futures::{JsFuture, spawn_local};

    let Some(client) = client else {
        log!("navigate: no originating client; skipping redirect");
        return;
    };
    let client_id = client.0.clone();
    let href = href.to_owned();

    let global: web_sys::ServiceWorkerGlobalScope = match js_sys::global().dyn_into() {
        Ok(g) => g,
        Err(_) => {
            log!("navigate: not in a service worker scope; skipping redirect");
            return;
        }
    };

    // `clients.get(id)` resolves the live `Client` handle; post the message
    // on it. Done on a spawned task so the caller isn't blocked on the
    // round-trip (the navigate is fire-and-forget).
    spawn_local(async move {
        let client_value = match JsFuture::from(global.clients().get(&client_id)).await {
            Ok(value) if !value.is_undefined() && !value.is_null() => value,
            Ok(_) => {
                log!("navigate: originating client {client_id} is gone; skipping redirect");
                return;
            }
            Err(e) => {
                log!("navigate: clients.get failed: {e:?}");
                return;
            }
        };
        let Ok(client) = client_value.dyn_into::<web_sys::Client>() else {
            log!("navigate: clients.get did not yield a Client; skipping redirect");
            return;
        };

        // `{ type: "navigate", href }` — the page's `<tonk-host>` listens
        // for `navigate` messages and assigns `window.location`.
        let message = js_sys::Object::new();
        let _ = js_sys::Reflect::set(
            &message,
            &JsValue::from_str("type"),
            &JsValue::from_str("navigate"),
        );
        let _ = js_sys::Reflect::set(
            &message,
            &JsValue::from_str("href"),
            &JsValue::from_str(&href),
        );
        if navigation != Navigation::Push {
            let _ = js_sys::Reflect::set(&message, &JsValue::from_str("replace"), &JsValue::TRUE);
        }
        if navigation == Navigation::Route {
            let _ = js_sys::Reflect::set(&message, &JsValue::from_str("reload"), &JsValue::FALSE);
        }
        if let Err(e) = client.post_message(&message) {
            log!("navigate: post_message(navigate) failed: {e:?}");
        }
    });
}

/// Navigation is a page capability, and this host has no page: the
/// target is logged so a host shell (CLI, TUI) that tails the log can
/// still present it. The triggering command has already done its work —
/// only the convenience redirect is absent, mirroring the "client is
/// gone" path above.
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
pub(crate) fn notify_navigate(client: Option<&crate::router::ClientId>, href: &str) {
    let _ = client;
    log!("navigate: no page on this host; the target was {href}");
}

/// No page on this host either; see [`notify_navigate`].
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
pub(crate) fn notify_replace(client: Option<&crate::router::ClientId>, href: &str) {
    notify_navigate(client, href);
}

/// No page on this host either; see [`notify_navigate`].
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
pub(crate) fn notify_replace_route(client: Option<&crate::router::ClientId>, href: &str) {
    notify_navigate(client, href);
}

/// Ask every other top-level document to reload after the active browser
/// profile changes. The message carries no profile or account identifier.
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
pub(crate) fn notify_profile_changed(except: Option<&crate::router::ClientId>) {
    use wasm_bindgen::{JsCast, JsValue};
    use wasm_bindgen_futures::{JsFuture, spawn_local};

    let except = except.map(|client| client.0.clone());
    let global: web_sys::ServiceWorkerGlobalScope = match js_sys::global().dyn_into() {
        Ok(global) => global,
        Err(_) => {
            log!("profile change: not in a service worker scope; skipping reload broadcast");
            return;
        }
    };
    spawn_local(async move {
        let options = web_sys::ClientQueryOptions::new();
        options.set_type(web_sys::ClientType::Window);
        let windows = match JsFuture::from(global.clients().match_all_with_options(&options)).await
        {
            Ok(windows) => windows,
            Err(error) => {
                log!("profile change: clients.matchAll failed: {error:?}");
                return;
            }
        };
        let message = js_sys::Object::new();
        let _ = js_sys::Reflect::set(
            &message,
            &JsValue::from_str("type"),
            &JsValue::from_str("profile-changed"),
        );
        for value in js_sys::Array::from(&windows).iter() {
            let Ok(client) = value.dyn_into::<web_sys::Client>() else {
                continue;
            };
            if client.frame_type() != web_sys::FrameType::TopLevel
                || except.as_deref() == Some(client.id().as_str())
            {
                continue;
            }
            if let Err(error) = client.post_message(&message) {
                log!("profile change: reload message failed: {error:?}");
            }
        }
    });
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
pub(crate) fn notify_profile_changed(_except: Option<&crate::router::ClientId>) {}

/// Tell every page that a space, or with `None` the account, was moved by a
/// newer version of tonk, so the page can ask for the update: it owns the
/// reload, and no guest frame can perform one. The message is
/// `{ type: "update-needed", space }`; a page shows it for the space it is
/// on, and for the account wherever it is. With `arrived` false none of the
/// space's content is on this device, and the message says so
/// (`arrived: false`): there is nothing here to go on reading.
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
pub(crate) fn notify_outdated(space: Option<&str>, arrived: bool) {
    use wasm_bindgen::JsValue;

    tell_pages(outdated_message(space, arrived));

    fn outdated_message(space: Option<&str>, arrived: bool) -> JsValue {
        let message = js_sys::Object::new();
        let _ = js_sys::Reflect::set(&message, &"type".into(), &"update-needed".into());
        if let Some(space) = space {
            let _ = js_sys::Reflect::set(&message, &"space".into(), &space.into());
        }
        if !arrived {
            let _ = js_sys::Reflect::set(&message, &"arrived".into(), &JsValue::FALSE);
        }
        message.into()
    }
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
pub(crate) fn notify_outdated(_space: Option<&str>, _arrived: bool) {}

/// Tell every page that a space, or with `None` the profile, has the library of
/// a newer version of tonk: `{ type: "update-needed", library: true, space }`.
/// All of it can be read, edited and synced as before.
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
pub(crate) fn notify_later_library(space: Option<&str>) {
    let message = js_sys::Object::new();
    let set = |name: &str, value: wasm_bindgen::JsValue| {
        let _ = js_sys::Reflect::set(&message, &name.into(), &value);
    };
    set("type", "update-needed".into());
    set("library", true.into());
    if let Some(space) = space {
        set("space", space.into());
    }
    tell_pages(message.into());
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
pub(crate) fn notify_later_library(_space: Option<&str>) {}

/// Post `message` to every top document.
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
fn tell_pages(message: wasm_bindgen::JsValue) {
    use wasm_bindgen::JsCast;
    use wasm_bindgen_futures::{JsFuture, spawn_local};

    let Ok(global) = js_sys::global().dyn_into::<web_sys::ServiceWorkerGlobalScope>() else {
        return;
    };
    spawn_local(async move {
        let options = web_sys::ClientQueryOptions::new();
        options.set_type(web_sys::ClientType::Window);
        let windows = match JsFuture::from(global.clients().match_all_with_options(&options)).await
        {
            Ok(windows) => windows,
            Err(error) => {
                log!("update needed: clients.matchAll failed: {error:?}");
                return;
            }
        };
        for value in js_sys::Array::from(&windows).iter() {
            let Ok(client) = value.dyn_into::<web_sys::Client>() else {
                continue;
            };
            if client.frame_type() == web_sys::FrameType::TopLevel
                && let Err(error) = client.post_message(&message)
            {
                log!("update needed: message failed: {error:?}");
            }
        }
    });
}

/// Tell every page that an earlier release wrote the account it is signed in
/// to, which this trial leaves as it is: `{ type: "earlier-account" }`.
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
pub(crate) fn notify_earlier_account() {
    // A release asks for the move in the place of the page.
    if dialog_reactor::trial::build() == dialog_reactor::trial::Build::Release {
        return;
    }
    let message = js_sys::Object::new();
    let _ = js_sys::Reflect::set(&message, &"type".into(), &"earlier-account".into());
    tell_pages(message.into());
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
pub(crate) fn notify_earlier_account() {}

/// Tell the page a join ran on that the space it opens was moved by a newer
/// version of tonk: `{ type: "update-needed", join: true }`.
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
pub(crate) fn notify_join_outdated(client: Option<&crate::router::ClientId>) {
    use wasm_bindgen::{JsCast, JsValue};
    use wasm_bindgen_futures::{JsFuture, spawn_local};

    let Some(client) = client else { return };
    let client_id = client.0.clone();
    let Ok(global) = js_sys::global().dyn_into::<web_sys::ServiceWorkerGlobalScope>() else {
        return;
    };
    spawn_local(async move {
        let Ok(client) = JsFuture::from(global.clients().get(&client_id)).await else {
            return;
        };
        let Ok(client) = client.dyn_into::<web_sys::Client>() else {
            log!("update needed: the page that joined is gone");
            return;
        };
        let message = js_sys::Object::new();
        let _ = js_sys::Reflect::set(&message, &"type".into(), &"update-needed".into());
        let _ = js_sys::Reflect::set(&message, &"join".into(), &JsValue::TRUE);
        if let Err(error) = client.post_message(&message) {
            log!("update needed: message to the joining page failed: {error:?}");
        }
    });
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
pub(crate) fn notify_join_outdated(_client: Option<&crate::router::ClientId>) {}

/// Ask the ORIGINATING document to reload after the active branch changes
/// under it. Its own requests are fenced from here on (a stale context
/// generation answers 409), and a command cannot be awaited from the page
/// the way the old endpoints were, so the worker says when the swap is
/// done rather than the page guessing.
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
pub(crate) fn notify_profile_changed_to(client: Option<&crate::router::ClientId>) {
    use wasm_bindgen::{JsCast, JsValue};
    use wasm_bindgen_futures::{JsFuture, spawn_local};

    let Some(client) = client else {
        log!("profile change: no originating client; nothing to reload");
        return;
    };
    let client_id = client.0.clone();
    let global: web_sys::ServiceWorkerGlobalScope = match js_sys::global().dyn_into() {
        Ok(global) => global,
        Err(_) => {
            log!("profile change: not in a service worker scope; skipping reload");
            return;
        }
    };
    spawn_local(async move {
        let client = match JsFuture::from(global.clients().get(&client_id)).await {
            Ok(value) if !value.is_undefined() && !value.is_null() => value,
            Ok(_) => {
                log!("profile change: originating client {client_id} is gone; skipping reload");
                return;
            }
            Err(error) => {
                log!("profile change: clients.get failed: {error:?}");
                return;
            }
        };
        let Ok(client) = client.dyn_into::<web_sys::Client>() else {
            log!("profile change: clients.get did not yield a Client; skipping reload");
            return;
        };
        let message = js_sys::Object::new();
        let _ = js_sys::Reflect::set(
            &message,
            &JsValue::from_str("type"),
            &JsValue::from_str("profile-changed"),
        );
        if let Err(error) = client.post_message(&message) {
            log!("profile change: reload message to the origin failed: {error:?}");
        }
    });
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
pub(crate) fn notify_profile_changed_to(_client: Option<&crate::router::ClientId>) {}

/// Post a typed launch-funnel success to the originating page.
///
/// The message never leaves the browser. It carries the local space routing
/// key so the page can hash it at the analytics boundary before capture.
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
pub(crate) fn notify_analytics(
    client: Option<&crate::router::ClientId>,
    event: tonk_worker_api::AnalyticsEvent,
) {
    use wasm_bindgen::JsCast;
    use wasm_bindgen_futures::{JsFuture, spawn_local};

    let Some(client) = client else {
        log!("analytics: no originating client; skipping event");
        return;
    };
    let client_id = client.0.clone();
    let message = tonk_worker_api::AnalyticsMessage::new(event);

    let global: web_sys::ServiceWorkerGlobalScope = match js_sys::global().dyn_into() {
        Ok(global) => global,
        Err(_) => {
            log!("analytics: not in a service worker scope; skipping event");
            return;
        }
    };

    spawn_local(async move {
        let client_value = match JsFuture::from(global.clients().get(&client_id)).await {
            Ok(value) if !value.is_undefined() && !value.is_null() => value,
            Ok(_) => {
                log!("analytics: originating client {client_id} is gone; skipping event");
                return;
            }
            Err(error) => {
                log!("analytics: clients.get failed: {error:?}");
                return;
            }
        };
        let Ok(client) = client_value.dyn_into::<web_sys::Client>() else {
            log!("analytics: clients.get did not yield a Client; skipping event");
            return;
        };
        let message = match serde_wasm_bindgen::to_value(&message) {
            Ok(message) => message,
            Err(error) => {
                log!("analytics: failed to serialize event: {error}");
                return;
            }
        };
        if let Err(error) = client.post_message(&message) {
            log!("analytics: post_message failed: {error:?}");
        }
    });
}

/// A launch-funnel event with no page to deliver it to — dropped, like
/// the "client is gone" path above. Analytics capture is a browser
/// concern; a native host has nowhere (and no reason) to send it.
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
pub(crate) fn notify_analytics(
    client: Option<&crate::router::ClientId>,
    event: tonk_worker_api::AnalyticsEvent,
) {
    let _ = (client, event);
}

/// Ask the originating document to run a WebAuthn ceremony the worker
/// cannot: it has no `window`. The page answers through the ordinary API
/// (`POST /api/identity/root`), which is what the worker then waits on.
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
/// Ask the page to add an account, on behalf of `space`.
///
/// Sent when a share cannot proceed because nothing is registered. The
/// worker owns that judgement — the page is told what to do, not why —
/// and does not wait: the registration UI may take a ceremony, an email
/// round trip, or never finish, and a handler held open across that is
/// held open forever. The share resumes when the account facts land.
pub(crate) async fn request_account_link(
    client: &crate::router::ClientId,
    space: &str,
) -> Result<(), crate::TonkWorkerError> {
    use crate::TonkWorkerError;
    use wasm_bindgen::JsCast;
    use wasm_bindgen_futures::JsFuture;

    let global: web_sys::ServiceWorkerGlobalScope = js_sys::global()
        .dyn_into()
        .map_err(|_| TonkWorkerError::Internal("not in a service worker scope".to_string()))?;
    let value = JsFuture::from(global.clients().get(&client.0))
        .await
        .map_err(|error| TonkWorkerError::Internal(format!("clients.get failed: {error:?}")))?;
    if value.is_undefined() || value.is_null() {
        return Err(TonkWorkerError::Conflict(format!(
            "the originating client {} is gone",
            client.0
        )));
    }
    let client: web_sys::Client = value
        .dyn_into()
        .map_err(|_| TonkWorkerError::Internal("clients.get did not yield a Client".to_string()))?;
    let message = tonk_worker_api::LinkAccountRequest {
        message_type: tonk_worker_api::LINK_ACCOUNT.to_string(),
        space: space.to_owned(),
    };
    let message = serde_wasm_bindgen::to_value(&message)
        .map_err(|error| TonkWorkerError::Internal(format!("serialize request: {error}")))?;
    client
        .post_message(&message)
        .map_err(|error| TonkWorkerError::Internal(format!("post_message failed: {error:?}")))
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
pub(crate) async fn request_webauthn(
    client: &crate::router::ClientId,
    request: tonk_worker_api::WebAuthnKind,
) -> Result<(), crate::TonkWorkerError> {
    request_webauthn_with(client, request, None, None).await
}

/// [`request_webauthn`], carrying what the worker will do once the page
/// has answered.
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
pub(crate) async fn request_webauthn_with(
    client: &crate::router::ClientId,
    request: tonk_worker_api::WebAuthnKind,
    intent: Option<tonk_worker_api::CustodyIntent>,
    credential_id: Option<String>,
) -> Result<(), crate::TonkWorkerError> {
    request_webauthn_for(client, request, intent, credential_id, false).await
}

/// [`request_webauthn_with`], saying whether this browser signed in with
/// the account's recovery phrase and so holds no passkey for it.
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
pub(crate) async fn request_webauthn_for(
    client: &crate::router::ClientId,
    request: tonk_worker_api::WebAuthnKind,
    intent: Option<tonk_worker_api::CustodyIntent>,
    credential_id: Option<String>,
    phrase_only: bool,
) -> Result<(), crate::TonkWorkerError> {
    use crate::TonkWorkerError;
    use wasm_bindgen::JsCast;
    use wasm_bindgen_futures::JsFuture;

    let global: web_sys::ServiceWorkerGlobalScope = js_sys::global()
        .dyn_into()
        .map_err(|_| TonkWorkerError::Internal("not in a service worker scope".to_string()))?;
    let value = JsFuture::from(global.clients().get(&client.0))
        .await
        .map_err(|error| TonkWorkerError::Internal(format!("clients.get failed: {error:?}")))?;
    if value.is_undefined() || value.is_null() {
        return Err(TonkWorkerError::Conflict(format!(
            "the originating client {} is gone",
            client.0
        )));
    }
    let client: web_sys::Client = value
        .dyn_into()
        .map_err(|_| TonkWorkerError::Internal("clients.get did not yield a Client".to_string()))?;
    let message = tonk_worker_api::WebAuthnRequest {
        message_type: tonk_worker_api::WEBAUTHN.to_string(),
        request,
        intent,
        credential_id,
        phrase_only,
    };
    let message = serde_wasm_bindgen::to_value(&message)
        .map_err(|error| TonkWorkerError::Internal(format!("serialize request: {error}")))?;
    // Only a top-level document can run WebAuthn, and only it listens
    // for this. A command asserted from a sealed guest arrives from the
    // guest's own client, so the ask goes to the top-level windows of
    // this origin instead; the one holding the guest is among them, and
    // the relay in each answers at most once.
    if client.frame_type() == web_sys::FrameType::TopLevel {
        return client
            .post_message(&message)
            .map_err(|error| TonkWorkerError::Internal(format!("post_message failed: {error:?}")));
    }
    let options = web_sys::ClientQueryOptions::new();
    options.set_type(web_sys::ClientType::Window);
    let windows = JsFuture::from(global.clients().match_all_with_options(&options))
        .await
        .map_err(|error| {
            TonkWorkerError::Internal(format!("clients.matchAll failed: {error:?}"))
        })?;
    let mut asked = 0;
    for window in js_sys::Array::from(&windows).iter() {
        let Ok(window) = window.dyn_into::<web_sys::Client>() else {
            continue;
        };
        if window.frame_type() != web_sys::FrameType::TopLevel {
            continue;
        }
        if window.post_message(&message).is_ok() {
            asked += 1;
        }
    }
    if asked == 0 {
        return Err(TonkWorkerError::Conflict(
            "no top-level page is open to run the passkey ceremony".into(),
        ));
    }
    Ok(())
}

/// No page exists on this host to show a registration UI, so the ask is
/// refused up front — the same outcome as the browser's "originating
/// client is gone", and the caller's refusal reporting carries it to
/// whoever asked.
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
pub(crate) async fn request_account_link<'a>(
    client: &'a crate::router::ClientId,
    space: &'a str,
) -> Result<(), crate::TonkWorkerError> {
    let _ = (client, space);
    Err(crate::TonkWorkerError::Conflict(
        "no page is available on this host to add an account".to_string(),
    ))
}

/// A WebAuthn ceremony needs a top-level document, and this host has
/// none — refused rather than stubbed, so callers report the refusal
/// (via `ceremony::report` and friends) instead of silently succeeding.
/// A host that grows its own credential ceremony replaces this seam.
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
pub(crate) async fn request_webauthn(
    client: &crate::router::ClientId,
    request: tonk_worker_api::WebAuthnKind,
) -> Result<(), crate::TonkWorkerError> {
    request_webauthn_with(client, request, None, None).await
}

/// [`request_webauthn`], carrying what the worker would do once a page
/// answered — see the native `request_webauthn` above for why this is a
/// refusal.
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
pub(crate) async fn request_webauthn_with(
    client: &crate::router::ClientId,
    request: tonk_worker_api::WebAuthnKind,
    intent: Option<tonk_worker_api::CustodyIntent>,
    credential_id: Option<String>,
) -> Result<(), crate::TonkWorkerError> {
    let _ = (client, request, intent, credential_id);
    Err(crate::TonkWorkerError::Conflict(
        "no page is available on this host to run a passkey ceremony".to_string(),
    ))
}

/// [`request_webauthn_with`], saying whether this browser signed in with
/// the account's recovery phrase; refused on this host just the same.
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
pub(crate) async fn request_webauthn_for(
    client: &crate::router::ClientId,
    request: tonk_worker_api::WebAuthnKind,
    intent: Option<tonk_worker_api::CustodyIntent>,
    credential_id: Option<String>,
    phrase_only: bool,
) -> Result<(), crate::TonkWorkerError> {
    let _ = phrase_only;
    request_webauthn_with(client, request, intent, credential_id).await
}

/// Go home: send the page that asked back to the hub.
#[dialog_capability::provider]
impl dialog_capability::Provider<tonk_schema::command::Home> for crate::router::CommandEnv {
    async fn execute(
        &self,
        _command: tonk_schema::command::Home,
    ) -> tonk_schema::invocation::Outcome {
        notify_navigate(self.client(), "/");
        // Going home is all this command does, so with no page to send
        // there it did nothing, and says so. Whether a page that is known
        // received the message is not: the post is fire-and-forget and
        // reports nothing back.
        if self.client().is_none() {
            return Err(tonk_schema::invocation::Failure::new(
                "there is no page to send home",
            ));
        }
        tonk_schema::invocation::Done::nothing()
    }
}

#[cfg(all(test, not(all(target_arch = "wasm32", target_os = "unknown"))))]
mod tests {
    use crate::router::command::tests::native::test_state;
    use crate::router::{CommandEnv, CommandOrigin};

    /// `home` with no page to send home did nothing, and its outcome says
    /// so rather than reporting success.
    #[dialog_common::test]
    async fn it_fails_home_when_no_page_asked() {
        let state = test_state().await;
        let env = CommandEnv::new(state, CommandOrigin::default());
        let command = tonk_schema::command::Home {
            this: "id:home".parse().unwrap(),
            time: 0.0,
        };
        let outcome =
            dialog_capability::Provider::<tonk_schema::command::Home>::execute(&env, command).await;
        assert!(matches!(&outcome, Err(failure) if failure.0.contains("no page")));
    }
}
