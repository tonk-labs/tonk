//! Consumer-side helpers for dispatching the four operation
//! events and reading their results.
//!
//! Consumers call these from Rust without thinking about the
//! event-construction boilerplate. Each helper:
//!
//! 1. Builds a `CustomEvent` with `bubbles: true, composed: true,
//!    cancelable: true` and the appropriate detail shape.
//! 2. Dispatches on the consumer element.
//! 3. Reads `event.defaultPrevented` to detect whether an
//!    installed host (or the guest relay) handled the event.
//! 4. For one-shots, awaits `detail.result`; for subscribe,
//!    returns the `detail.subscription` handle.
//!
//! These helpers are pure event dispatchers — they do not touch
//! the worker directly. The host element owns all IO.

use js_sys::{Function, Object, Promise, Reflect};

use crate::error::{ErrorDetail, ErrorKind};
use wasm_bindgen::JsCast;
use wasm_bindgen::JsValue;
use wasm_bindgen_futures::JsFuture;
use web_sys::{CustomEvent, CustomEventInit, Element, window};

use crate::{Move, context, events};

/// Handle to an open subscription. Hold it for the subscription's
/// lifetime; call `.cancel()` to tear down, or drop it (no-op —
/// the host will detect detach via `consumer.isConnected`).
pub struct Subscription {
    cancel_fn: Option<Function>,
    consumer: Element,
}

impl Subscription {
    /// Cancel the subscription. Idempotent — subsequent calls
    /// do nothing.
    pub fn cancel(&mut self) {
        if let Some(f) = self.cancel_fn.take() {
            let _ = f.call0(&JsValue::UNDEFINED);
        }
    }

    /// Dispatch `tonk-unsubscribe` on the consumer element. Use
    /// this from `disconnected_callback` as a backstop — the host
    /// also detects detach via `isConnected`.
    pub fn dispatch_unsubscribe(&self) {
        dispatch_unsubscribe(&self.consumer);
    }
}

impl Drop for Subscription {
    fn drop(&mut self) {
        self.cancel();
    }
}

/// Dispatch `tonk-query` on `consumer` with the given query body,
/// then await `detail.result`. Returns the parsed JSON response
/// as a `JsValue`.
pub async fn query(consumer: &Element, query_body: &JsValue) -> Result<JsValue, ErrorDetail> {
    query_with_route(consumer, query_body, None, None, false).await
}

/// Like [`query`], but with an explicit cross-repo route: `space` (a
/// repository name/DID) and `branch`. When `space` is `Some`, the dispatched
/// event's `detail` is stamped with that route (and `profile = false`) so it
/// wins over any `with` ancestor context — see [`apply_route`]. With
/// `space = None` this is identical to [`query`].
pub async fn query_with_route(
    consumer: &Element,
    query_body: &JsValue,
    space: Option<&str>,
    branch: Option<&str>,
    profile: bool,
) -> Result<JsValue, ErrorDetail> {
    let detail = Object::new();
    Reflect::set(&detail, &"query".into(), query_body).ok();
    apply_route(&detail, space, branch, profile);
    let result_promise = dispatch_one_shot(consumer, events::QUERY, &detail)?;
    let result = JsFuture::from(result_promise)
        .await
        .map_err(|e| js_to_error(&e))?;
    Ok(result)
}

/// Stamp an explicit cross-repo route onto a one-shot/subscribe `detail`.
///
/// Routing context normally resolves at handle time from the consumer's
/// nearest `with` ancestor. A caller with an explicit route (e.g. the portal
/// bridge relaying a sealed guest's forwarded `with` context, which the
/// guest's own relay already resolved) pre-fills the detail fields, and the
/// host honors those over the `with` ancestry. `profile` is forced to
/// `false` because an explicit repository route must override a
/// `…@profile` ancestor context (which would otherwise re-target the
/// profile endpoint). When `space` is `None` the detail is left bare so
/// `with` resolution proceeds as usual.
fn apply_route(detail: &Object, space: Option<&str>, branch: Option<&str>, profile: bool) {
    // A profile route targets the profile-as-repository endpoint: there is no
    // named `space`, just the branch. Stamp the flag and branch and return.
    if profile {
        Reflect::set(detail, &"profile".into(), &JsValue::TRUE).ok();
        if let Some(branch) = branch {
            Reflect::set(detail, &"branch".into(), &JsValue::from_str(branch)).ok();
        }
        return;
    }
    let Some(space) = space else {
        return;
    };
    Reflect::set(detail, &"space".into(), &JsValue::from_str(space)).ok();
    Reflect::set(
        detail,
        &"branch".into(),
        &JsValue::from_str(branch.unwrap_or("main")),
    )
    .ok();
    Reflect::set(detail, &"profile".into(), &JsValue::FALSE).ok();
}

/// Dispatch `tonk-claim` on `consumer` with the given structured
/// transact request, await `detail.result`.
pub async fn claim(consumer: &Element, request: &JsValue) -> Result<JsValue, ErrorDetail> {
    claim_with_route(consumer, request, None, None, false).await
}

/// Like [`claim`], but with an explicit cross-repo route (`space`/`branch`/
/// `profile`). See [`query_with_route`] / `apply_route` for the routing
/// semantics. A transact relayed from a sealed guest's `<tonk-repository
/// profile>` context needs the profile flag stamped or it falls back to the
/// bare `/transact` endpoint (405). With `space = None` and `profile = false`
/// this is identical to [`claim`].
pub async fn claim_with_route(
    consumer: &Element,
    request: &JsValue,
    space: Option<&str>,
    branch: Option<&str>,
    profile: bool,
) -> Result<JsValue, ErrorDetail> {
    let detail = Object::new();
    Reflect::set(&detail, &"request".into(), request).ok();
    apply_route(&detail, space, branch, profile);
    let result_promise = dispatch_one_shot(consumer, events::CLAIM, &detail)?;
    let result = JsFuture::from(result_promise)
        .await
        .map_err(|e| js_to_error(&e))?;
    Ok(result)
}

/// Dispatch `tonk-evaluate` on `consumer` with the given raw
/// notation text, await `detail.result`.
///
/// `transact` controls the worker's commit step (mirrors the
/// `/evaluate?transact=` query). Pass `false` to project what the
/// document *would* do — queries run, mutations are dropped — so a
/// half-typed buffer can preview results without committing. Pass
/// `true` for an explicit submit that should land.
pub async fn evaluate(
    consumer: &Element,
    document: &str,
    transact: bool,
) -> Result<JsValue, ErrorDetail> {
    let detail = Object::new();
    Reflect::set(&detail, &"document".into(), &JsValue::from_str(document)).ok();
    Reflect::set(&detail, &"transact".into(), &JsValue::from_bool(transact)).ok();
    let result_promise = dispatch_one_shot(consumer, events::EVALUATE, &detail)?;
    let result = JsFuture::from(result_promise)
        .await
        .map_err(|e| js_to_error(&e))?;
    Ok(result)
}

/// Send `event`, `{nonce, after, fired}` of a drawn view, to the worker that
/// keeps it, and give the status of the answer and the answer. One that is
/// `leaving` is sent though the page goes, and for a `consumer` that has left
/// the page too.
pub async fn fire(consumer: &Element, event: &JsValue) -> Result<(u16, JsValue), ErrorDetail> {
    let detail = Object::new();
    Reflect::set(&detail, &"event".into(), event).ok();
    let promise = dispatch_for(consumer, events::FIRE, &detail)?;
    let result = JsFuture::from(promise).await.map_err(|e| js_to_error(&e))?;
    let field = |name: &str| Reflect::get(&result, &name.into()).unwrap_or(JsValue::UNDEFINED);
    let status = field("status").as_f64().unwrap_or_default() as u16;
    Ok((status, field("answer")))
}

/// Have the space `consumer` shows moved to this release, as the person chose.
/// The streams that wait for the move go on with it.
pub async fn move_space(consumer: &Element, choice: Move) -> Result<(), ErrorDetail> {
    let detail = Object::new();
    let choice = match choice {
        Move::Convert => "convert",
        Move::Send => "send",
        Move::Read => "read",
    };
    Reflect::set(&detail, &"choice".into(), &choice.into()).ok();
    let promise = dispatch_one_shot(consumer, events::MOVE, &detail)?;
    let moved = JsFuture::from(promise).await;
    moved.map(|_| ()).map_err(|e| js_to_error(&e))
}

/// Leave the account this page is signed in to. The page loads anew after it.
pub async fn sign_out(consumer: &Element) -> Result<(), ErrorDetail> {
    let left = dispatch_one_shot(consumer, events::SIGN_OUT, &Object::new())?;
    let left = JsFuture::from(left).await;
    left.map(|_| ()).map_err(|e| js_to_error(&e))
}

/// Leave `events` of the view `consumer` draws to be posted should the page go
/// before it sends them, in place of what `key` left before. None take it back.
pub fn leave(consumer: &Element, key: &str, events: &[JsValue]) {
    let detail = Object::new();
    let events: js_sys::Array = events.iter().collect();
    Reflect::set(&detail, &"key".into(), &key.into()).ok();
    Reflect::set(&detail, &"events".into(), &events).ok();
    let _ = dispatch_for(consumer, events::LEAVE, &detail);
}

/// Dispatch `event_name` on `consumer`. Nothing hears an element that stands
/// nowhere, so the page asks for that one, for the branch it is of.
fn dispatch_for(
    consumer: &Element,
    event_name: &str,
    detail: &Object,
) -> Result<Promise, ErrorDetail> {
    let page = window().and_then(|window| window.document()?.document_element());
    match page {
        Some(page) if !consumer.is_connected() => {
            if let Ok(Some(location)) = context::resolve_with(consumer) {
                let (space, branch, profile) = context::route_of(&location);
                apply_route(detail, space.as_deref(), branch.as_deref(), profile);
            }
            dispatch_one_shot(&page, event_name, detail)
        }
        _ => dispatch_one_shot(consumer, event_name, detail),
    }
}

/// Have `view`, `{model, view, entity, wire}`, drawn for `consumer`, retrying
/// as [`subscribe_claimed`] does. Frames arrive via
/// `consumer.draw(frame, { reconnect })`, and `error` and `notice` as for any
/// subscription.
pub async fn draw_claimed(consumer: &Element, view: &JsValue) -> Result<Subscription, ErrorDetail> {
    claimed(consumer, || {
        open(
            consumer,
            events::DRAW,
            "view",
            view,
            None,
            None,
            None,
            false,
        )
    })
    .await
}

/// Dispatch `tonk-subscribe` on `consumer` with the given query
/// body and optional tag. Returns a subscription handle. Frames
/// arrive via `consumer.reset(conclusions, { tag })` /
/// `consumer.update(delta, { tag })` / `consumer.error(detail,
/// { tag })` method calls.
pub fn subscribe(
    consumer: &Element,
    query_body: &JsValue,
    tag: Option<&JsValue>,
) -> Result<Subscription, ErrorDetail> {
    subscribe_with_route(consumer, query_body, tag, None, None, false)
}

/// [`subscribe`], retrying while no subscription has been established.
///
/// A subscription is installed by dispatching a DOM event some host's
/// document-level listener must claim, and boots race: a guest coming
/// up while its host installs — or while a service-worker swap restarts
/// everything — dispatches into silence, and the one-shot failure left
/// the view subscribed to NOTHING. That is the wedge a reload "fixed":
/// the element sat on its loading state forever while a calmer boot
/// subscribed fine. Bounded, so a genuinely hostless document still
/// fails, loudly, after a few seconds.
///
/// "Established" is the test, not "claimed" — see
/// [`subscription_not_established`]. A host that claims the event and
/// then bails without writing a handle leaves the consumer exactly as
/// subscribed-to-nothing as one that never listened, and only the
/// second was ever retried.
pub async fn subscribe_claimed(
    consumer: &Element,
    query_body: &JsValue,
    tag: Option<&JsValue>,
) -> Result<Subscription, ErrorDetail> {
    subscribe_claimed_with_route(consumer, query_body, tag, None, None, false).await
}

/// [`subscribe_with_route`], with the same claim-retry as
/// [`subscribe_claimed`].
pub async fn subscribe_claimed_with_route(
    consumer: &Element,
    query_body: &JsValue,
    tag: Option<&JsValue>,
    space: Option<&str>,
    branch: Option<&str>,
    profile: bool,
) -> Result<Subscription, ErrorDetail> {
    claimed(consumer, || {
        subscribe_with_route(consumer, query_body, tag, space, branch, profile)
    })
    .await
}

/// `subscribe`, tried until it is established or the element is gone.
async fn claimed(
    consumer: &Element,
    subscribe: impl Fn() -> Result<Subscription, ErrorDetail>,
) -> Result<Subscription, ErrorDetail> {
    let mut not_established = None;
    let mut was_connected = false;
    for attempt in 0..12u32 {
        if attempt > 0 {
            crate::ops::wait_ms(250 * attempt.min(4) as i32).await;
        }
        // A detached consumer's event reaches no host, so dispatching
        // would only burn an attempt. One that has not connected YET (the
        // reaction queue delivers `connectedCallback` before the element
        // is in the document) keeps its place in the window; one that was
        // in the document and left is done: if it comes back, its own
        // `connectedCallback` subscribes afresh, and nothing should be
        // waiting on the element it used to be.
        if !consumer.is_connected() {
            let diagnostics = dispatch_diagnostics(consumer);
            if was_connected {
                return Err(ErrorDetail::new(
                    ErrorKind::Network,
                    format!("tonk-subscribe: consumer left the document ({diagnostics})"),
                ));
            }
            not_established = Some(ErrorDetail::new(
                ErrorKind::Network,
                format!("tonk-subscribe: consumer never entered the document ({diagnostics})"),
            ));
            continue;
        }
        was_connected = true;
        match subscribe() {
            Ok(subscription) => return Ok(subscription),
            Err(error) if subscription_not_established(&error) => not_established = Some(error),
            Err(error) => return Err(error),
        }
    }
    Err(not_established.unwrap_or_else(|| {
        ErrorDetail::new(ErrorKind::Network, "tonk-subscribe: never established")
    }))
}

/// Whether `error` means NO SUBSCRIPTION EXISTS YET — as opposed to a
/// subscription that was established and then went wrong.
///
/// Both ways a dispatch can come back empty belong here, because a boot
/// race produces either one depending on how far the host had got:
///
/// - nobody claimed the event: no host listener was installed yet;
/// - a host claimed it and wrote no `detail.subscription`: the listener
///   ran and bailed before installing a handle. `claim_event` calls
///   `prevent_default()` at the TOP of the handler, so every early
///   return below it — a malformed `with`, an unresolved routing
///   context — lands here rather than looking unclaimed.
///
/// Only the first was retried, and the second is the one a space page
/// hits: navigating client-side connects the display before its routing
/// context is stamped, the host refuses a routeless subscription, and
/// the view then waits on a subscription that was never opened. Nothing
/// re-dispatches, so it waits forever — which is why a reload appeared
/// to fix it. Both are transient in the same way, and both deserve the
/// same bounded retry.
fn subscription_not_established(error: &ErrorDetail) -> bool {
    error.message.contains("no host claimed")
        || error.message.contains("did not write detail.subscription")
}

/// Like [`subscribe`], but with an explicit cross-repo route (`space`/`branch`).
/// See [`query_with_route`] / `apply_route` for the routing semantics. With
/// `space = None` this is identical to [`subscribe`].
pub fn subscribe_with_route(
    consumer: &Element,
    query_body: &JsValue,
    tag: Option<&JsValue>,
    space: Option<&str>,
    branch: Option<&str>,
    profile: bool,
) -> Result<Subscription, ErrorDetail> {
    let body = query_body;
    open(
        consumer,
        events::SUBSCRIBE,
        "query",
        body,
        tag,
        space,
        branch,
        profile,
    )
}

/// Dispatch `event`, which opens a stream, asking `body` as `asked`.
#[allow(clippy::too_many_arguments)]
fn open(
    consumer: &Element,
    event: &str,
    asked: &str,
    body: &JsValue,
    tag: Option<&JsValue>,
    space: Option<&str>,
    branch: Option<&str>,
    profile: bool,
) -> Result<Subscription, ErrorDetail> {
    let detail = Object::new();
    Reflect::set(&detail, &asked.into(), body).ok();
    if let Some(t) = tag {
        Reflect::set(&detail, &"tag".into(), t).ok();
    }
    apply_route(&detail, space, branch, profile);
    let init = CustomEventInit::new();
    init.set_detail(&detail);
    init.set_bubbles(true);
    init.set_composed(true);
    init.set_cancelable(true);
    let ev = CustomEvent::new_with_event_init_dict(event, &init).map_err(|e| {
        ErrorDetail::new(
            ErrorKind::Network,
            format!("{event} event construction: {e:?}"),
        )
    })?;
    let _ = consumer.dispatch_event(&ev);
    if !ev.default_prevented() {
        return Err(ErrorDetail::new(
            ErrorKind::Network,
            format!(
                "{event}: no host claimed the event ({})",
                dispatch_diagnostics(consumer)
            ),
        ));
    }
    let subscription_obj = Reflect::get(&detail, &"subscription".into())
        .ok()
        .and_then(|v| v.dyn_into::<Object>().ok())
        .ok_or_else(|| {
            ErrorDetail::new(
                ErrorKind::Network,
                format!("{event}: host did not write detail.subscription"),
            )
        })?;
    let cancel_fn = Reflect::get(&subscription_obj, &"cancel".into())
        .ok()
        .and_then(|v| v.dyn_into::<Function>().ok());
    Ok(Subscription {
        cancel_fn,
        consumer: consumer.clone(),
    })
}

/// Dispatch `tonk-unsubscribe` on `consumer`, no detail. Used
/// from a consumer's `disconnected_callback`.
pub fn dispatch_unsubscribe(consumer: &Element) {
    let init = CustomEventInit::new();
    init.set_bubbles(true);
    init.set_composed(true);
    if let Ok(ev) = CustomEvent::new_with_event_init_dict(events::UNSUBSCRIBE, &init) {
        let _ = consumer.dispatch_event(&ev);
    }
}

/// Dispatch a one-shot operation event (`tonk-query` /
/// `tonk-claim` / `tonk-evaluate`) and return the `Promise` the
/// host wrote into `detail.result`.
fn dispatch_one_shot(
    consumer: &Element,
    event_name: &str,
    detail: &Object,
) -> Result<Promise, ErrorDetail> {
    // Make sure the window is alive — if not, we can't dispatch.
    let _ =
        window().ok_or_else(|| ErrorDetail::new(ErrorKind::Network, "no `window` available"))?;

    let init = CustomEventInit::new();
    init.set_detail(detail);
    init.set_bubbles(true);
    init.set_composed(true);
    init.set_cancelable(true);
    let ev = CustomEvent::new_with_event_init_dict(event_name, &init).map_err(|e| {
        ErrorDetail::new(
            ErrorKind::Network,
            format!("{event_name} event construction: {e:?}"),
        )
    })?;
    let _ = consumer.dispatch_event(&ev);
    if !ev.default_prevented() {
        return Err(ErrorDetail::new(
            ErrorKind::Network,
            format!(
                "{event_name}: no host claimed the event ({})",
                dispatch_diagnostics(consumer)
            ),
        ));
    }
    Reflect::get(detail, &"result".into())
        .ok()
        .and_then(|v| v.dyn_into::<Promise>().ok())
        .ok_or_else(|| {
            ErrorDetail::new(
                ErrorKind::Network,
                format!("{event_name}: host did not write detail.result"),
            )
        })
}

/// Diagnostic snapshot for an unclaimed dispatch. An event only reaches the
/// document listeners from a CONNECTED element (`connected=false` means the
/// consumer dispatched from a detached tree — the event bubbled to its
/// detached root and died there); `root` names that root
/// (`#document` / `#document-fragment` / an element tag).
fn dispatch_diagnostics(consumer: &Element) -> String {
    format!(
        "consumer=<{}> connected={} root={}",
        consumer.local_name(),
        consumer.is_connected(),
        consumer.get_root_node().node_name().to_lowercase(),
    )
}

/// Best-effort conversion of a rejected promise's value into an
/// `ErrorDetail`. The host serializes `ErrorDetail` via
/// `serde-wasm-bindgen`; here we read back the `kind` and
/// `message` fields by reflection (`ErrorDetail` only implements
/// `Serialize`, not `Deserialize`, so a round-trip via serde is
/// not possible).
fn js_to_error(value: &JsValue) -> ErrorDetail {
    let message = Reflect::get(value, &"message".into())
        .ok()
        .and_then(|v| v.as_string())
        .unwrap_or_else(|| format!("{value:?}"));
    ErrorDetail::new(ErrorKind::Network, message)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    use wasm_bindgen_test::wasm_bindgen_test_configure;
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    wasm_bindgen_test_configure!(run_in_browser);

    /// Both "no subscription exists" reports retry, and nothing else does.
    ///
    /// The second case is the one a space page hits: the host claims the
    /// event, refuses a subscription whose routing context has not been
    /// stamped yet, and writes no handle. It read as a permanent failure,
    /// so the view waited on a subscription nobody had opened — the
    /// "downloading" screen that only a reload cleared.
    #[dialog_common::test]
    fn it_retries_every_way_a_subscription_can_be_left_unopened() {
        let unclaimed = ErrorDetail::new(
            ErrorKind::Network,
            "tonk-subscribe: no host claimed the event (consumer=<tonk-display> connected=false)",
        );
        let no_handle = ErrorDetail::new(
            ErrorKind::Network,
            "tonk-subscribe: host did not write detail.subscription",
        );
        assert!(
            subscription_not_established(&unclaimed),
            "a dispatch no host listened for has opened nothing, so it retries"
        );
        assert!(
            subscription_not_established(&no_handle),
            "a host that claimed the event and wrote no handle has equally opened nothing"
        );

        // Anything else is a real answer about an established subscription
        // and must surface instead of being retried into a timeout.
        for message in [
            "tonk-subscribe event construction: JsValue(TypeError)",
            "tonk-subscribe: malformed with= attribute",
        ] {
            assert!(
                !subscription_not_established(&ErrorDetail::new(ErrorKind::Network, message)),
                "{message:?} is not an unopened subscription, so it must not be retried"
            );
        }
    }
}
