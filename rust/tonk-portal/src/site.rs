//! `<tonk-site with="…" allow="…" path="…">` — the sealed routing element.
//!
//! `<tonk-site>` is a portal that routes: it registers a per-tab site for its
//! path on the branch its `with` attribute names, then renders the matched
//! route inside its own sealed iframe (reusing the portal machinery). It is
//! the recursive unit of the UI — the top page mounts one, a space's chrome
//! mounts a nested one for the repo, and so on; each owns one isolation
//! boundary.
//!
//! `with` (the context, `branch@repo`) and `allow` (the reach its guest may
//! ask for: `*`, `self`, or explicit locations) are **both required** — a
//! site missing or malforming either renders a visible error at connect.
//! There is no inheritance and no defaulting: every site is fully
//! self-describing, so privilege never leaks downward.
//!
//! Flow on connect (and on navigation):
//! 1. Parse `with` + `allow`; take the path from the `path` attribute (a
//!    nested router; the top page's mount keeps it synced to the location).
//! 2. Assert the transient `:tonk/load` claim routed at `with` → the SW
//!    stamps the tab's `:tonk/site` on that branch (matching the path
//!    against its page paths).
//! 3. Set the iframe `content` to the `:tonk/site` display and bring up the
//!    sealed iframe via [`connect_portal`], passing `with`/`allow` so the
//!    bridge pins un-routed guest operations and enforces the reach. The
//!    guest's `<tonk-display>` subscribes to the site and renders the
//!    matched `{concept}`; a later route change restamps the site, and the
//!    subscription re-renders — downward propagation with no custom channel.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use custom_elements::CustomElement;
use tonk_host::consumer::{self, Subscription};
use tonk_host::location::{Allow, Location};
use tonk_host::waits;
use tonk_worker_api::{Invocation, InvokeRequest};
use wasm_bindgen::closure::Closure;
use wasm_bindgen::{JsCast, JsValue};
use wasm_bindgen_futures::spawn_local;
use web_sys::{Element, HtmlElement, HtmlIFrameElement, window};

use crate::bridge::PortalState;
use crate::shared::{connect_portal, install_method_shims};

mod boot;

pub(crate) use boot::refused;

/// Shared cell holding the portal state once the iframe is up. An `Rc` so the
/// async site-registration task can hold it across the await and hand it to
/// `connect_portal`.
type StateCell = Rc<RefCell<Option<Rc<RefCell<PortalState>>>>>;

/// The `<tonk-site>` element. Holds the shared [`PortalState`] once its iframe is
/// up (`None` until the async site registration completes).
#[derive(Default)]
pub(crate) struct TonkSite {
    inner: StateCell,
    /// The self-heal subscription on this site's own `:tonk/site` stamp.
    /// Held for the element's lifetime; its `Drop` cancels upstream.
    heal: Slot,
    /// Whether a resolve pass is already queued for this turn, and why.
    /// The renderer writes `with`, `allow` and `path` one `setAttribute` at
    /// a time; each fires a callback, and they all coalesce into the one
    /// queued pass, which reads the attributes as they stand once the burst
    /// is over.
    scheduled: Rc<Cell<Option<Trigger>>>,
    /// Whether this element has been connected before, so a later connect
    /// is counted as a remount rather than a first mount.
    connected_before: bool,
}

/// What a site watches. Dropping a subscription cancels it.
#[derive(Default)]
struct Watches {
    /// Its stamp on the branch it names.
    stamp: Option<Subscription>,
    /// Its stamp on the branch that is read meanwhile ([`READS_ATTR`]).
    aside: Option<Subscription>,
}

type Slot = Rc<RefCell<Watches>>;

/// Why `<tonk-site>` is resolving its route, so a guest frame it builds is
/// counted under the cause that made it build one.
#[derive(Clone, Copy)]
enum Trigger {
    /// The element was connected for the first time.
    Mount,
    /// The element was connected again after being disconnected.
    Remount,
    /// `path`, `with` or `allow` changed on a connected element.
    Navigation,
    /// The person asked a site that failed to load to try again.
    Retry,
}

impl Trigger {
    fn guest_boot(self) -> &'static str {
        use tonk_common::diagnostics::names;
        match self {
            Trigger::Mount => names::SITE_GUEST_BOOT_MOUNT,
            Trigger::Remount => names::SITE_GUEST_BOOT_REMOUNT,
            Trigger::Navigation => names::SITE_GUEST_BOOT_NAVIGATION,
            Trigger::Retry => names::SITE_GUEST_BOOT_RETRY,
        }
    }
}

impl CustomElement for TonkSite {
    fn shadow() -> bool {
        false
    }

    fn observed_attributes() -> &'static [&'static str] {
        &["path", "with", "allow"]
    }

    fn inject_children(&mut self, _this: &HtmlElement) {}

    fn connected_callback(&mut self, this: &HtmlElement) {
        let trigger = if self.connected_before {
            Trigger::Remount
        } else {
            Trigger::Mount
        };
        self.connected_before = true;
        self.schedule(this, trigger);
        // Navigation is just a `path` attribute change, handled by
        // `attribute_changed_callback`. The element never reads `window.location`;
        // whoever mounts the top-level site (`ui.rs`) owns updating `path` on URL
        // change, so this element stays uniform for top-level and nested alike.
    }

    fn disconnected_callback(&mut self, this: &HtmlElement) {
        teardown(&self.inner);
        // Cancel the self-heal subscription (Drop cancels upstream), and drop
        // its probe with it: a probe left behind would read as "already
        // watching" when the element is reconnected, and the heal would
        // never subscribe again.
        self.heal.take();
        if let Ok(Some(probe)) = this.query_selector(":scope > [data-site-heal]") {
            probe.remove();
        }
        stop_reading(this);
    }

    fn attribute_changed_callback(
        &mut self,
        this: &HtmlElement,
        name: String,
        old: Option<String>,
        new: Option<String>,
    ) {
        // Re-resolve on a client-side navigation or a re-stamped context: the
        // chrome sets/updates/removes `path` in place when the route's `{rest}`
        // changes (e.g. `/space/{id}/inspector` → `/space/{id}` removes it), and
        // a template re-stamp can rewrite `with`/`allow`. The `<tonk-site>`
        // re-asserts `:tonk/load` against the same site entity so the live
        // subscription re-renders.
        //
        // `with`/`allow` skip the first-set callback (the initial values are
        // handled by `connected_callback`) — NOTE the `custom-elements` JS shim
        // coerces a null `oldValue` to `""`, so a first set arrives as
        // `Some("")`, never `None`. `path` must NOT apply that skip: an absent
        // path is a routed state (`/`), so the empty → value transition IS a
        // navigation (the bare space route gaining a `{rest}` sub-path), not
        // mount noise. Pre-connect callbacks are already no-ops inside
        // `resolve_and_render` (`is_connected` gate), and every callback in
        // one turn coalesces into a single pass (`schedule`).
        let first_set = old.as_deref().is_none_or(str::is_empty);
        let re_route = match name.as_str() {
            "path" => old != new,
            "with" | "allow" => !first_set && old != new,
            _ => false,
        };
        if re_route {
            leave_word_to_space(this);
            self.schedule(this, Trigger::Navigation);
        }
    }
}

impl TonkSite {
    /// Queue one resolve pass for this turn, unless one is already queued.
    ///
    /// Deciding per callback was the bug this guards: a space-to-space
    /// switch writes `with`, then `allow`, then `path`, and each callback
    /// judged iframe reuse against the state from before any of them had
    /// run. None matched, so each built its own iframe and the next tore it
    /// down again: two or three guest boots for one navigation, each a blank
    /// frame and a spinner. One pass after the burst sees the final
    /// attributes and builds (or reuses) once.
    fn schedule(&self, this: &HtmlElement, trigger: Trigger) {
        // A connect in the burst names the pass: the attribute writes
        // around it are part of mounting, not a navigation.
        if let Some(queued) = self.scheduled.get() {
            if matches!(queued, Trigger::Navigation) {
                self.scheduled.set(Some(trigger));
            }
            return;
        }
        self.scheduled.set(Some(trigger));
        let host = this.clone();
        let cell = self.inner.clone();
        let heal = self.heal.clone();
        let scheduled = self.scheduled.clone();
        // Deferred off the callback: rendering touches the element's method
        // delegates and the bridge, and doing that inside a custom-element
        // callback re-enters the lock the `custom_elements` runtime holds
        // ("cannot recursively acquire mutex"). A microtask still runs
        // before the browser paints, so the burst never shows half-applied.
        spawn_local(async move {
            let _ =
                wasm_bindgen_futures::JsFuture::from(js_sys::Promise::resolve(&JsValue::UNDEFINED))
                    .await;
            let trigger = scheduled.take().unwrap_or(Trigger::Navigation);
            resolve_and_render(&host, cell.clone(), trigger);
            install_self_heal(&host, cell, heal);
        });
    }
}

/// Tear down the portal iframe held by `cell`, if any.
///
/// TWO-PHASE: sever the comms (aborts + port closes via `clear_subs`),
/// unload the guest realm so it tears down on its own schedule, and only
/// remove the element a tick later. Synchronously destroying a live nested
/// guest (running wasm, brokered ports, its own nested frames) from inside a
/// render pass is the pattern the browser process has crashed under — give
/// the unload a turn to settle first.
///
/// The unload goes through the frame's own `location.replace()`, NOT through
/// `iframe.src = "about:blank"`. Setting `src` *navigates* the frame, and a
/// frame navigation appends an entry to the JOINT session history — so every
/// teardown left a Back step behind, and the user had to press Back several
/// times to leave a page they had navigated to once. `location.replace()`
/// unloads the realm while replacing the current entry rather than adding one.
fn teardown(cell: &StateCell) {
    if let Some(state) = cell.borrow_mut().take() {
        let mut s = state.borrow_mut();
        s.disposed = true;
        s.clear_subs();
        if let Some(iframe) = s.iframe.take() {
            crate::bridge::unregister_portal(&iframe);
            let _ = iframe.remove_attribute("srcdoc");
            // Replace (don't push) the frame's entry. If the content window is
            // unreachable (already detached), the frame is on its way out
            // anyway and the element removal below finishes the job.
            if let Some(frame_window) = iframe.content_window() {
                let _ = frame_window.location().replace("about:blank");
            }
            spawn_local(async move {
                let promise = js_sys::Promise::new(&mut |resolve, _reject| {
                    if let Some(win) = window() {
                        let _ = win
                            .set_timeout_with_callback_and_timeout_and_arguments_0(&resolve, 100);
                    }
                });
                let _ = wasm_bindgen_futures::JsFuture::from(promise).await;
                if let Some(parent) = iframe.parent_node() {
                    let _ = parent.remove_child(&iframe);
                }
            });
        }
    }
}

/// Read and parse a required routing attribute off the site. `Ok(None)`
/// means an unresolved template placeholder (skip this render — the real
/// frame re-sets the attribute and re-runs); `Err` is the visible-error
/// case (missing or malformed).
fn required_attribute<T: std::str::FromStr>(
    host: &HtmlElement,
    name: &str,
) -> Result<Option<T>, String>
where
    T::Err: std::fmt::Display,
{
    let Some(value) = host.get_attribute(name).filter(|v| !v.is_empty()) else {
        return Err(format!("missing required {name} attribute"));
    };
    if value.contains('{') {
        return Ok(None);
    }
    value
        .parse()
        .map(Some)
        .map_err(|error| format!("malformed {name}={value:?}: {error}"))
}

/// Render a visible mount error into the site element. A site missing or
/// malforming `with`/`allow` must fail loudly at connect — never a silent
/// deny at query time.
fn render_site_error(host: &HtmlElement, message: &str) {
    tonk_common::log!("tonk-site: {message}");
    host.set_text_content(Some(&format!("tonk-site: {message}")));
    let _ = host.set_attribute("data-state", "malformed");
}

/// Resolve the path + the `with`/`allow` attributes, register the site, and
/// bring up the sealed iframe rendering the matched route. A missing or
/// malformed `with`/`allow` renders a visible error; a failed registration
/// leaves the element empty rather than throwing.
fn resolve_and_render(this: &HtmlElement, cell: StateCell, trigger: Trigger) {
    let host = this.clone();

    // Attribute callbacks fire on `setAttribute` even before the element is
    // connected, i.e. mid-way through the mounter writing the attribute set.
    // Only a connected site renders; `connected_callback` runs the first
    // real pass once the element (with all its attributes) is in the tree.
    if !host.is_connected() {
        return;
    }

    // Both routing attributes are REQUIRED: every site is fully
    // self-describing (no inheritance, no defaulting), so privilege never
    // leaks downward. An unresolved `{…}` placeholder in either skips this
    // render; the stamped frame re-sets the attribute and re-runs.
    let with: Location = match required_attribute(&host, "with") {
        Ok(Some(with)) => with,
        Ok(None) => return,
        Err(message) => return render_site_error(&host, &message),
    };
    let allow: Allow = match required_attribute(&host, "allow") {
        Ok(Some(allow)) => allow,
        Ok(None) => return,
        Err(message) => return render_site_error(&host, &message),
    };
    let (with, allow) = match aside(&host) {
        Some(aside) => read_from(&with, allow, aside),
        None => (with, allow),
    };
    // Clear a previous pass's visible error (a re-stamp can heal a
    // malformed site) so the error text never lingers next to the iframe.
    if host.get_attribute("data-state").as_deref() == Some("malformed") {
        host.set_text_content(None);
        let _ = host.remove_attribute("data-state");
    }
    // `<tonk-site>` routes the `path` attribute it is given, defaulting to the
    // branch root (`/`) when absent. It NEVER reads `window.location` itself —
    // the top-level mount is given the document path explicitly (by `ui.rs`, which
    // reads the location + listens for navigation and sets `path`), so the element
    // is uniform: top-level and nested both just route their `path`.
    let path = crate::site_content::routed_path(host.get_attribute("path"));

    // A `{…}` left in the path is an unresolved template (a partial substitution
    // mid-render before the real frame lands). Skip; the real frame re-sets
    // `path` and re-runs this.
    if path.contains('{') {
        return;
    }

    // The site entity this element renders against. Minted ONCE (reused across
    // re-resolves/navigations) so a navigation re-asserts `:tonk/load` against the
    // same entity — the cardinality-one `:tonk/site` fields supersede in place and
    // the live subscription re-renders, no teardown. Per-element, so two
    // `<tonk-site>`s on one page never share a site entity (even on one branch).
    let site = site_entity(&host);

    // Register the site by asserting a transient `:tonk/load { this: site, path }`
    // through the regular transact API. The claim dispatches bare on this
    // element, so it resolves against the site's own `with` attribute — at
    // the top page via the installed host, in a guest via the relay's
    // forwarded route (judged by the enclosing portal's `allow`). The SW's
    // `LoadHandler` matches `path` against the route table and stamps
    // `:tonk/site` onto `site`.
    let request = load_claim(&site, &path);
    // This runs from the pass `TonkSite::schedule` queued, already off the
    // custom-element callback, so it can tear down and rebuild the portal
    // directly.
    //
    // Bring the iframe up FIRST, then fire the load claim WITHOUT awaiting it. The
    // iframe boot (wasm + Web Awesome + chrome upgrade) has no dependency on the
    // `:tonk/site` stamp landing first: the guest's `<tonk-display model=xyz.tonk/site>`
    // SUBSCRIBES to the site entity, so whenever the stamp lands the subscription
    // delivers the frame and the content renders. Awaiting the claim's `/transact`
    // round-trip before the bring-up serialized the two — the iframe sat idle for
    // the whole round-trip before it even started booting — so overlap them.
    // A pure path change re-routes IN PLACE: with a live iframe already
    // connected under the same `with`/`allow`, only the `:tonk/load` re-claim
    // is needed — the guest's `:tonk/site` subscription delivers the new
    // route's frame and the render diff restamps the chrome's bindings
    // (the nested `<tonk-site with="main@{id}">`, the FAB's
    // `data-space={id}`) inside the running guest. Rebuilding here would
    // throw away the booted wasm on every navigation. Only a reach change
    // (different `with`/`allow`) or a missing/dead iframe rebuilds.
    let reuse = cell.borrow().as_ref().is_some_and(|state| {
        let s = state.borrow();
        !s.disposed
            && s.iframe.as_ref().is_some_and(|f| f.is_connected())
            && s.same_route(&with, &allow)
    });
    if !reuse {
        tonk_common::diagnostics::count(trigger.guest_boot());
        render_in_iframe(&host, &cell, &site, with, allow);
        boot::begin(&host, &cell);
    } else if let Some(state) = cell.borrow().as_ref() {
        tonk_common::diagnostics::count(tonk_common::diagnostics::names::SITE_REROUTE);
        crate::bridge::refresh_context(&host, state);
    }
    spawn_local(async move {
        // A claim the worker could not take once (a restarting worker, a
        // dropped port) gets one more try a second later. A second failure
        // is shown: without the stamp the guest would wait forever.
        let target = claimant(&host);
        let Err(error) = tonk_host::consumer::claim(&target, &request).await else {
            return;
        };
        tonk_common::log!("tonk-site: load claim failed for {path}: {error:?}");
        boot::sleep(CLAIM_RETRY_MS).await;
        if !host.is_connected() {
            return;
        }
        if let Err(error) = tonk_host::consumer::claim(&target, &request).await {
            tonk_common::log!("tonk-site: load claim failed again for {path}: {error:?}");
            // A branch that is moved first, or waits for that, takes no claim.
            // The self-heal's stream says so, and the claim is made again when
            // the branch answers.
            if host.is_connected() && !host.has_attribute(MOVING_ATTR) {
                boot::fail(&host, &cell, boot::DID_NOT_LOAD);
            }
        }
    });
}

/// Marks a site whose branch an earlier release wrote, until it is moved to
/// this one's format: the self-heal's stream says so.
const MOVING_ATTR: &str = "data-site-moving";

/// Where a site reads from while its space waits to be moved: the `with` this
/// is meant for, and the location of the branch that shows what is here. The
/// self-heal's stream names it, and the site returns to its own branch as soon
/// as that answers.
const READS_ATTR: &str = "data-site-reads";

/// The branch `host` reads from in place of the one it names, if it does.
fn aside(host: &Element) -> Option<Location> {
    let reads = host.get_attribute(READS_ATTR)?;
    let (with, aside) = reads.split_once(' ')?;
    if host.get_attribute("with").as_deref() != Some(with) {
        return None;
    }
    aside.parse().ok()
}

/// What a guest of `with` that may reach `allow` reads at `aside` and may
/// reach there: that in place of `with`, and nothing more.
fn read_from(with: &Location, allow: Allow, aside: Location) -> (Location, Allow) {
    let allow = match allow {
        Allow::Any => Allow::Any,
        Allow::Only(locations) => {
            let reached = locations
                .into_iter()
                .map(|location| match location.same_reach(with) {
                    true => aside.clone(),
                    false => location,
                });
            Allow::Only(reached.collect())
        }
    };
    (aside, allow)
}

/// The element that claims for the site: it routes by its own `with`.
pub(crate) fn claimant(host: &Element) -> Element {
    let reader = aside(host).and_then(|_| {
        let reader = host.query_selector(":scope > [data-site-reader]");
        reader.ok().flatten()
    });
    reader.unwrap_or_else(|| host.clone())
}

/// Have the site show the branch `name` of its space until its own answers.
fn start_reading(host: &HtmlElement, cell: &StateCell, slot: &Slot, name: &str) {
    let Some(with) = host.get_attribute("with") else {
        return;
    };
    let Ok(own) = with.parse::<Location>() else {
        return;
    };
    let mut location = own;
    location.branch = Some(name.to_owned());
    if aside(host).as_ref() == Some(&location) {
        return;
    }
    stop_reading(host);
    let document = window().and_then(|window| window.document());
    let Some(Ok(reader)) = document.map(|document| document.create_element("span")) else {
        return;
    };
    let at = location.to_string();
    let _ = reader.set_attribute("hidden", "");
    let _ = reader.set_attribute("data-site-reader", "");
    let _ = reader.set_attribute("with", &at);
    let _ = host.append_child(&reader);
    let _ = host.set_attribute(READS_ATTR, &format!("{with} {at}"));
    resolve_and_render(host, cell.clone(), Trigger::Navigation);

    // Its stamp is lost with the worker as any is.
    let host_for_frame = host.clone();
    let reset: Closure<dyn FnMut(JsValue, JsValue)> =
        Closure::new(move |payload: JsValue, _opts: JsValue| {
            if js_sys::Array::from(&payload).length() == 0 {
                heal_claim(&host_for_frame);
            }
        });
    let _ = js_sys::Reflect::set(&reader, &"reset".into(), &reset.into_js_value());
    let Some(body) = heal_query(&site_entity(host)) else {
        return;
    };
    let slot = slot.clone();
    spawn_local(async move {
        let tag = JsValue::from_str("site-reader");
        match consumer::subscribe_claimed(&reader, &body, Some(&tag)).await {
            Ok(subscription) if reader.is_connected() => {
                slot.borrow_mut().aside = Some(subscription);
            }
            Ok(_) => {}
            Err(error) => tonk_common::log!("tonk-site: reader subscribe failed: {error:?}"),
        }
    });
}

/// Whether the site is the account's and opens the page of a space.
fn opens_space(host: &Element) -> bool {
    let of_account = host
        .get_attribute("with")
        .and_then(|with| with.parse::<Location>().ok())
        .is_some_and(|with| with.profile());
    let path = host.get_attribute("path").unwrap_or_default();
    of_account && path.trim_start_matches('/').starts_with("space/")
}

/// While the account is read from, its page of a space doesn't say what the
/// account waits for: the space says what it waits for itself, and one that
/// waits for nothing can be written to.
fn leave_word_to_space(host: &Element) {
    if host.has_attribute(READS_ATTR) {
        boot::hide_failure(host, opens_space(host));
    }
}

/// Return to the branch the site names. `false` where it is there already.
fn stop_reading(host: &HtmlElement) -> bool {
    let read = host.has_attribute(READS_ATTR);
    let _ = host.remove_attribute(READS_ATTR);
    if let Ok(Some(reader)) = host.query_selector(":scope > [data-site-reader]") {
        reader.remove();
    }
    read
}

/// How long a failed `:tonk/load` claim waits before its one retry.
const CLAIM_RETRY_MS: i32 = 1_000;

/// Install the self-heal subscription: watch this site's own `:tonk/site`
/// stamp (the `path` field on the site entity) and, whenever a frame comes
/// back EMPTY, re-assert the `:tonk/load` claim for the current `path`.
///
/// The stamp lives in the service worker's in-memory overlay: a stopped or
/// replaced worker loses it, and without this the reconnected site display
/// serves an empty frame forever — the never-ending spinner. Empty frame ⇒
/// "my stamp vanished" ⇒ re-claim; the fresh stamp re-renders the guest in
/// place. Data-driven, so it heals ANY overlay loss, and self-limiting: a
/// re-claim that lands produces a non-empty frame, and an unchanged empty
/// state pushes no further frames.
///
/// The subscription rides a hidden probe child (its own `reset` property),
/// not the site element itself — the portal's `reset` shim is the bridge
/// relay's. The probe carries a copy of the site's `with`, so every resolve
/// pass calls this again: a probe already watching the current `with` is
/// kept, and one left on a previous `with` (a space-to-space switch of a
/// nested site) is replaced, or it would go on healing the old branch while
/// the new one stays unstamped. A site that first connected with a
/// `{…}`-placeholder `with` gets its heal on the pass that resolves it.
/// Deferred a microtask: inside a render pass this callback can be
/// delivered after the element was detached again (the reaction-queue
/// hazard), and the dispatch must come from a connected tree.
fn install_self_heal(this: &HtmlElement, cell: StateCell, slot: Slot) {
    let host = this.clone();
    spawn_local(async move {
        let _ = wasm_bindgen_futures::JsFuture::from(js_sys::Promise::resolve(&JsValue::UNDEFINED))
            .await;
        if !host.is_connected() {
            return;
        }
        // The probe routes by the site's OWN `with` (routing is self-only, no
        // ancestor walk); without one it would subscribe to a bare `/query`, a
        // 404 the heal then retries forever. A `{…}` placeholder (unstamped
        // template) waits for the pass that resolves it.
        let Some(with) = host
            .get_attribute("with")
            .filter(|v| !v.is_empty() && !v.contains('{'))
        else {
            return;
        };
        let current = host
            .query_selector(":scope > [data-site-heal]")
            .ok()
            .flatten();
        if let Some(existing) = current {
            if existing.get_attribute("with").as_deref() == Some(with.as_str()) {
                return;
            }
            existing.remove();
            // Dropping the subscriptions cancels the old branch's watch.
            slot.take();
            if aside(&host).is_none() {
                stop_reading(&host);
            }
        }
        let Some(document) = window().and_then(|w| w.document()) else {
            return;
        };
        let Ok(probe) = document.create_element("span") else {
            return;
        };
        let _ = probe.set_attribute("hidden", "");
        let _ = probe.set_attribute("data-site-heal", "");
        let _ = probe.set_attribute("with", &with);
        let _ = host.append_child(&probe);

        let site = site_entity(&host);
        let (host_for_frame, cell_for_frame) = (host.clone(), cell.clone());
        let slot_for_frame = slot.clone();
        let reset: Closure<dyn FnMut(JsValue, JsValue)> =
            Closure::wrap(Box::new(move |payload: JsValue, _opts: JsValue| {
                let _ = host_for_frame.remove_attribute(MOVING_ATTR);
                let stamped = js_sys::Array::from(&payload).length() != 0;
                if stop_reading(&host_for_frame) {
                    // It is moved: what the space itself holds is shown, in
                    // the place of what was here before.
                    slot_for_frame.borrow_mut().aside = None;
                    boot::answered(&host_for_frame, &cell_for_frame, true);
                    boot::remove_failure(&host_for_frame);
                    let cell = cell_for_frame.clone();
                    return resolve_and_render(&host_for_frame, cell, Trigger::Navigation);
                }
                boot::answered(&host_for_frame, &cell_for_frame, stamped);
                if !stamped {
                    heal_claim(&host_for_frame);
                }
            }));
        let _ = js_sys::Reflect::set(&probe, &"reset".into(), reset.as_ref());
        reset.forget();

        let (host_for_notice, slot_for_notice) = (host.clone(), slot.clone());
        let of_profile = with.parse::<Location>().is_ok_and(|with| with.profile());
        let waited_for = match of_profile {
            true => waits::of_account,
            false => waits::of,
        };
        let notice: Closure<dyn FnMut(JsValue, JsValue)> =
            Closure::wrap(Box::new(move |payload: JsValue, _opts: JsValue| {
                let control = js_sys::Reflect::get(&payload, &"control".into()).ok();
                match control.and_then(|control| control.as_string()).as_deref() {
                    // Not here yet, which is no stamp either.
                    Some("pending") => heal_claim(&host_for_notice),
                    control => {
                        let _ = host_for_notice.set_attribute(MOVING_ATTR, "");
                        let reads = js_sys::Reflect::get(&payload, &"reads".into()).ok();
                        let reads = reads.and_then(|reads| reads.as_string());
                        let step = js_sys::Reflect::get(&payload, &"step".into()).ok();
                        let step = step.and_then(|step| step.as_string());
                        match (control.and_then(waited_for), reads) {
                            (Some(waits), Some(reads)) => {
                                boot::answered(&host_for_notice, &cell, true);
                                start_reading(&host_for_notice, &cell, &slot_for_notice, &reads);
                                let (host, cell) = (host_for_notice.clone(), cell.clone());
                                let slot = slot_for_notice.clone();
                                boot::read(&host_for_notice, waits, move || {
                                    watch_again(&host, cell.clone(), slot.clone());
                                });
                                leave_word_to_space(&host_for_notice);
                            }
                            (Some(waits), None) => {
                                let (host, cell) = (host_for_notice.clone(), cell.clone());
                                let slot = slot_for_notice.clone();
                                boot::wait(&host_for_notice, &cell.clone(), waits, move || {
                                    watch_again(&host, cell.clone(), slot.clone());
                                });
                            }
                            // It is being moved now, step by step.
                            (None, _) if step.is_some() => {
                                let title = match of_profile {
                                    true => waits::MIGRATING_ACCOUNT,
                                    false => waits::MIGRATING,
                                };
                                let step = step.unwrap_or_default();
                                boot::moving(&host_for_notice, &cell, title, &step);
                            }
                            // Or is about to be, which the guest says.
                            (None, _) => boot::answered(&host_for_notice, &cell, true),
                        }
                    }
                }
            }));
        let _ = js_sys::Reflect::set(&probe, &"notice".into(), notice.as_ref());
        notice.forget();

        let body = match heal_query(&site) {
            Some(body) => body,
            None => return,
        };
        let tag = JsValue::from_str("site-heal");
        match consumer::subscribe_claimed(&probe, &body, Some(&tag)).await {
            // A probe replaced while its subscribe was in flight drops the
            // late subscription rather than overwrite its successor's.
            Ok(subscription) if probe.is_connected() => {
                slot.borrow_mut().stamp = Some(subscription);
            }
            Ok(_) => {}
            Err(error) => {
                tonk_common::log!("tonk-site: heal subscribe failed: {error:?}");
            }
        }
    });
}

/// Watch the site's stamp by a new stream. The worker that waits to move the
/// branch tries at once for it, and it says anew what is waited for.
fn watch_again(host: &HtmlElement, cell: StateCell, slot: Slot) {
    if let Ok(Some(probe)) = host.query_selector(":scope > [data-site-heal]") {
        probe.remove();
    }
    slot.borrow_mut().stamp = None;
    install_self_heal(host, cell, slot);
}

/// Re-assert the `:tonk/load` claim for the site's CURRENT path — the heal
/// action when the stamp has vanished. Skips an unresolved `{…}` path (the
/// stamped frame re-runs the resolve, which claims itself).
fn heal_claim(host: &Element) {
    let path = host
        .get_attribute("path")
        .filter(|p| !p.is_empty())
        .unwrap_or_else(|| "/".to_owned());
    if path.contains('{') {
        return;
    }
    let path = if path.starts_with('/') {
        path
    } else {
        format!("/{path}")
    };
    let Ok(html_host) = host.clone().dyn_into::<HtmlElement>() else {
        return;
    };
    let site = site_entity(&html_host);
    let request = load_claim(&site, &path);
    let host = claimant(host);
    spawn_local(async move {
        if let Err(error) = consumer::claim(&host, &request).await {
            tonk_common::log!("tonk-site: heal claim failed for {path}: {error:?}");
        }
    });
}

/// The heal subscription's body: the site entity's stamped `path` — one
/// cardinality-one field, so an empty frame is exactly "no stamp".
fn heal_query(site: &str) -> Option<JsValue> {
    let body = format!(
        r#"{{"predicate":{{"with":{{"path":{{"the":"xyz.tonk.site/path","as":"Text","cardinality":"one"}}}}}},"terms":{{"this":{site:?},"path":{{"?":{{"name":"path"}}}}}}}}"#
    );
    js_sys::JSON::parse(&body).ok()
}

/// This element's site entity (`site:<uuid>`), minted once and stored on the
/// element's `data-site` attribute so re-resolves reuse it.
fn site_entity(host: &HtmlElement) -> String {
    if let Some(existing) = host.get_attribute("data-site").filter(|s| !s.is_empty()) {
        return existing;
    }
    let site = format!("site:{}", random_uuid());
    let _ = host.set_attribute("data-site", &site);
    site
}

/// A random uuid via `crypto.randomUUID()` (reflected so no extra web-sys
/// feature). Falls back to a timestamp-derived id if unavailable.
fn random_uuid() -> String {
    use wasm_bindgen::JsValue;
    use web_sys::js_sys::{Function, Reflect};
    (|| {
        let win = window()?;
        let crypto = Reflect::get(&win, &JsValue::from_str("crypto")).ok()?;
        let f = Reflect::get(&crypto, &JsValue::from_str("randomUUID"))
            .ok()?
            .dyn_into::<Function>()
            .ok()?;
        f.call0(&crypto).ok()?.as_string()
    })()
    .unwrap_or_else(|| format!("{:x}", web_sys::js_sys::Date::now() as u64))
}

/// The body the consumer `claim` API takes to send `:tonk/load` as `site`: a tab
/// that navigates stamps the same site anew. A branch nobody has made yet, or a
/// space not here yet, declares no command, and the worker has this one itself.
fn load_claim(site: &str, path: &str) -> wasm_bindgen::JsValue {
    use web_sys::js_sys::JSON;
    let invoke = InvokeRequest {
        invoke: Invocation {
            command: ":tonk/load".into(),
            record: [("path".to_string(), path.into())].into_iter().collect(),
            this: site.into(),
            followed_at: None,
        },
    };
    let body = serde_json::to_string(&invoke).unwrap_or_default();
    JSON::parse(&body).unwrap_or(wasm_bindgen::JsValue::NULL)
}

/// Size a routed site's iframe to the surrounding viewport.
fn style_site_iframe(iframe: &HtmlIFrameElement) {
    let style = iframe.style();
    // `<tonk-site>` itself is `display: contents` (a transparent routing
    // element), so the iframe sizes against the surrounding layout, not the
    // element. `100dvh`/`100%` are viewport-/parent-relative so the iframe
    // fills regardless of nesting (top-level body child, or a flex slot in a
    // space chrome) instead of collapsing to the iframe's intrinsic ~150px.
    let _ = style.set_property("width", "100%");
    let _ = style.set_property("height", "100dvh");
    let _ = style.set_property("flex", "1 1 auto");
    let _ = style.set_property("align-self", "stretch");
    let _ = style.set_property("border", "0");
    let _ = style.set_property("display", "block");
    // The element is appended before its srcdoc is assigned, and a runtime
    // guest receives its theme only after the bridge handshake. Paint behind
    // both document states so a nested site cannot expose the browser's white
    // iframe canvas while its dark guest is starting.
    let _ = style.set_property(
        "background-color",
        "var(--wa-color-surface-default, light-dark(#e8e6e4, #161313))",
    );
}

/// Build the guest content (the `:tonk/site` display) and bring up the sealed
/// iframe via [`connect_portal`]. The iframe always renders in `runtime` mode
/// (the guest needs our element runtime). If an iframe already exists (a
/// re-resolve), tear it down first so the new content replaces it.
///
/// The guest content carries no routing context of its own: the guest relay
/// forwards its `<tonk-display>`'s queries up to the parent, where the bridge
/// pins them to this site's `with`. So the `:tonk/site` display resolves
/// against exactly the branch the site was stamped on.
fn render_in_iframe(
    host: &HtmlElement,
    cell: &StateCell,
    site: &str,
    with: Location,
    allow: Allow,
) {
    // The display carries slotted placeholders for the pre-stamp window so it
    // shows a quiet spinner instead of flashing its loud `no-entity`
    // concept-mismatch dump while the SW is still stamping `:tonk/site`.
    let content = crate::site_content::guest_content(site);

    // Tear down any prior iframe so a re-resolve (navigation) replaces it.
    teardown(cell);

    // The iframe needs `content` + `runtime` to drive `connect_portal`.
    let _ = host.set_attribute("content", &content);
    let _ = host.set_attribute("runtime", "");

    // The site's parsed `with`/`allow` become the bridge's routing context
    // and reach: un-routed guest operations are pinned to `with`, and a
    // forwarded route is honored only if `allow` permits it (typed denial
    // otherwise).
    connect_portal(host, cell.as_ref(), Some(with), allow, style_site_iframe);
}

/// Register `<tonk-site>`. Idempotent. Installs the page-level `hello` /
/// runtime-injection message listener (the same one `<tonk-portal>` installs),
/// since `<tonk-site>` owns sealed iframes that hand-shake and request the
/// element runtime through it.
pub fn register() {
    // Expose this realm's counters as `globalThis.__tonkDiagnostics`.
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    tonk_common::diagnostics::install_global();
    crate::bridge::install_message_listener();
    boot::install_ready_listener();
    if let Some(win) = window()
        && win.custom_elements().get("tonk-site").is_undefined()
    {
        TonkSite::define("tonk-site");
        // Install the `reset` / `update` / `error` prototype shims that route
        // a host subscription's frames into this portal's per-instance
        // delegates (and thus out to the sealed guest as `subscribe-event`).
        // Without these the host calls `consumer.reset(...)` on a `<tonk-site>`
        // that has no such method and the frame is silently dropped.
        install_method_shims("tonk-site");
    }
}

#[cfg(all(test, target_arch = "wasm32", target_os = "unknown"))]
mod tests {
    use super::*;
    use js_sys::{Array, Function, Object, Promise, Reflect};
    use wasm_bindgen_test::wasm_bindgen_test_configure;
    use web_sys::CustomEvent;

    wasm_bindgen_test_configure!(run_in_browser);

    fn document() -> web_sys::Document {
        window().expect("window").document().expect("document")
    }

    /// Yield a few microtasks so deferred installs and spawned claims run.
    async fn flush() {
        for _ in 0..6 {
            let _ =
                wasm_bindgen_futures::JsFuture::from(Promise::resolve(&JsValue::UNDEFINED)).await;
        }
    }

    /// A minimal stand-in host: claims `tonk-subscribe` (recording the tag)
    /// and `tonk-claim` (recording the request), enough for the heal loop.
    struct FakeHost {
        container: Element,
        sub_tag: Rc<RefCell<Option<String>>>,
        claim_body: Rc<RefCell<Option<String>>>,
        /// When set, every `tonk-claim` is answered with a rejection.
        refuse_claims: Rc<Cell<bool>>,
        _listeners: Vec<Closure<dyn FnMut(CustomEvent)>>,
    }

    impl FakeHost {
        fn install() -> Self {
            let container = document().create_element("div").expect("div");
            document()
                .body()
                .expect("body")
                .append_child(&container)
                .expect("attach");
            let sub_tag = Rc::new(RefCell::new(None));
            let claim_body = Rc::new(RefCell::new(None));
            let refuse_claims = Rc::new(Cell::new(false));
            let mut listeners = Vec::new();
            {
                let sub_tag = sub_tag.clone();
                let cb: Closure<dyn FnMut(CustomEvent)> =
                    Closure::wrap(Box::new(move |ev: CustomEvent| {
                        ev.prevent_default();
                        let detail: Object = ev.detail().dyn_into().unwrap();
                        *sub_tag.borrow_mut() = Reflect::get(&detail, &"tag".into())
                            .ok()
                            .and_then(|t| t.as_string());
                        let sub = Object::new();
                        let cancel: Closure<dyn FnMut()> =
                            Closure::wrap(Box::new(move || {}) as Box<dyn FnMut()>);
                        let cancel_fn: Function = cancel.into_js_value().unchecked_into();
                        let _ = Reflect::set(&sub, &"cancel".into(), &cancel_fn);
                        let _ = Reflect::set(&detail, &"subscription".into(), &sub);
                    }) as Box<dyn FnMut(CustomEvent)>);
                let _ = container.add_event_listener_with_callback(
                    "tonk-subscribe",
                    cb.as_ref().unchecked_ref(),
                );
                listeners.push(cb);
            }
            {
                let claim_body = claim_body.clone();
                let refuse_claims = refuse_claims.clone();
                let cb: Closure<dyn FnMut(CustomEvent)> =
                    Closure::wrap(Box::new(move |ev: CustomEvent| {
                        ev.prevent_default();
                        let detail: Object = ev.detail().dyn_into().unwrap();
                        let request = Reflect::get(&detail, &"request".into()).unwrap();
                        *claim_body.borrow_mut() =
                            js_sys::JSON::stringify(&request).ok().map(String::from);
                        let result = if refuse_claims.get() {
                            Promise::reject(&JsValue::from_str("worker unreachable"))
                        } else {
                            Promise::resolve(&JsValue::from_str("ok"))
                        };
                        let _ = Reflect::set(&detail, &"result".into(), &result);
                    }) as Box<dyn FnMut(CustomEvent)>);
                let _ = container
                    .add_event_listener_with_callback("tonk-claim", cb.as_ref().unchecked_ref());
                listeners.push(cb);
            }
            Self {
                container,
                sub_tag,
                claim_body,
                refuse_claims,
                _listeners: listeners,
            }
        }
    }

    /// The heal loop: an EMPTY frame on the site's own stamp subscription
    /// re-asserts the `:tonk/load` claim for the current path (the stamp
    /// lives in the SW's in-memory overlay, so a worker restart loses it);
    /// a non-empty frame claims nothing.
    #[dialog_common::test]
    async fn it_reclaims_the_site_when_the_stamp_vanishes() {
        let fake = FakeHost::install();
        let host: HtmlElement = document()
            .create_element("tonk-site")
            .expect("site")
            .dyn_into()
            .expect("html element");
        let _ = host.set_attribute("path", "/space/x");
        let _ = host.set_attribute("data-site", "site:test-heal");
        // The site carries its own `with`; the heal probe copies it so its
        // subscription routes to the site's branch (self-only routing).
        let _ = host.set_attribute("with", "main@did:key:zSpace");
        fake.container.append_child(&host).expect("attach site");

        let slot = Slot::default();
        install_self_heal(&host, StateCell::default(), slot.clone());
        flush().await;
        assert_eq!(
            fake.sub_tag.borrow().as_deref(),
            Some("site-heal"),
            "the heal subscription opens once the site connects"
        );
        assert!(slot.borrow().stamp.is_some());

        let probe = host
            .query_selector("[data-site-heal]")
            .expect("query")
            .expect("probe mounted");
        let reset: Function = Reflect::get(&probe, &"reset".into())
            .expect("reset prop")
            .dyn_into()
            .expect("reset fn");

        // A non-empty frame is a live stamp: no claim.
        let full = Array::of1(&Object::new());
        let _ = reset.call2(&probe, &full, &JsValue::UNDEFINED);
        flush().await;
        assert!(
            fake.claim_body.borrow().is_none(),
            "a live stamp must not re-claim"
        );

        // An empty frame is a vanished stamp: re-claim the current path.
        let _ = reset.call2(&probe, &Array::new().into(), &JsValue::UNDEFINED);
        flush().await;
        let claim = fake.claim_body.borrow().clone().expect("claim dispatched");
        assert!(
            claim.contains("/space/x") && claim.contains("site:test-heal"),
            "the re-claim carries the current path and site entity, got: {claim}"
        );
    }

    /// Count the iframes added under `site`, through a JS `MutationObserver`
    /// (its records arrive as microtasks, which `flush` drains).
    fn count_iframe_builds(site: &HtmlElement) -> Object {
        let observe = Function::new_with_args(
            "site",
            "const box = {n: 0};\
             new MutationObserver((records) => {\
               for (const record of records)\
                 for (const node of record.addedNodes)\
                   if (node.tagName === 'IFRAME') box.n += 1;\
             }).observe(site, {childList: true});\
             return box;",
        );
        observe
            .call1(&JsValue::NULL, site)
            .expect("observer installed")
            .dyn_into()
            .expect("counter object")
    }

    fn builds(counter: &Object) -> f64 {
        Reflect::get(counter, &"n".into())
            .ok()
            .and_then(|n| n.as_f64())
            .unwrap_or(0.0)
    }

    /// A space-to-space switch writes `with`, `allow` and `path` one
    /// attribute at a time, all in one turn. The site must boot ONE guest
    /// for it: deciding reuse per attribute judged each write against the
    /// state from before any of them ran, and booted two or three guests,
    /// each tearing down the one before (a blank frame and the pulsing dot
    /// for every extra boot).
    #[dialog_common::test]
    async fn it_boots_one_guest_for_a_space_switch() {
        register();
        let fake = FakeHost::install();
        let host: HtmlElement = document()
            .create_element("tonk-site")
            .expect("site")
            .dyn_into()
            .expect("html element");
        let _ = host.set_attribute("with", "main@did:key:zSpaceA");
        let _ = host.set_attribute("allow", "main@did:key:zSpaceA");
        let counter = count_iframe_builds(&host);
        fake.container.append_child(&host).expect("attach site");
        flush().await;
        assert_eq!(builds(&counter), 1.0, "connecting boots the first guest");

        let _ = host.set_attribute("with", "main@did:key:zSpaceB");
        let _ = host.set_attribute("allow", "main@did:key:zSpaceB");
        let _ = host.set_attribute("path", "/inspector");
        flush().await;
        assert_eq!(
            builds(&counter),
            2.0,
            "one space switch boots exactly one more guest"
        );

        // A pure path change keeps the live guest.
        let _ = host.set_attribute("path", "/");
        flush().await;
        assert_eq!(builds(&counter), 2.0, "a path change re-routes in place");

        host.remove();
        fake.container.remove();
    }

    fn site(with: &str) -> HtmlElement {
        let host: HtmlElement = document()
            .create_element("tonk-site")
            .expect("site")
            .dyn_into()
            .expect("html element");
        let _ = host.set_attribute("with", with);
        let _ = host.set_attribute("allow", with);
        host
    }

    /// From the moment a guest frame is built until the guest answers the
    /// handshake, the site says it is starting; the answer ends that.
    #[dialog_common::test]
    async fn it_says_its_guest_is_starting_until_the_guest_answers() {
        register();
        let fake = FakeHost::install();
        let host = site("main@did:key:zBooting");
        fake.container.append_child(&host).expect("attach site");
        flush().await;
        assert_eq!(
            host.get_attribute(boot::SITE_STATE).as_deref(),
            Some("booting")
        );
        assert_eq!(host.get_attribute("aria-busy").as_deref(), Some("true"));

        let init = web_sys::CustomEventInit::new();
        init.set_bubbles(true);
        let ready = CustomEvent::new_with_event_init_dict("tonk:guest-ready", &init).unwrap();
        host.dispatch_event(&ready).unwrap();
        assert_eq!(
            host.get_attribute(boot::SITE_STATE).as_deref(),
            Some("ready")
        );
        assert!(host.get_attribute("aria-busy").is_none());

        host.remove();
        fake.container.remove();
    }

    /// A space of an earlier release takes no claim until it is moved. The
    /// site says so where a person can have it moved: what the guest draws may
    /// be anybody's, so a choice made there is refused. Once the branch
    /// answers, the page is loaded and the guest shown.
    #[dialog_common::test]
    async fn it_offers_to_convert_a_space_of_an_earlier_release_and_then_loads_it() {
        register();
        let fake = FakeHost::install();
        fake.refuse_claims.set(true);
        let host = site("main@did:key:zEarlier");
        fake.container.append_child(&host).expect("attach site");
        flush().await;
        let probe = || {
            let probe = host.query_selector(":scope > [data-site-heal]").unwrap();
            probe.expect("the site watches its stamp")
        };
        let hears = |method: &str, payload: &JsValue| {
            let method: Function = Reflect::get(&probe(), &method.into()).unwrap().into();
            method.call2(&probe(), payload, &JsValue::NULL).unwrap();
        };
        let waits_for = |control: &str| {
            let said = Object::new();
            Reflect::set(&said, &"control".into(), &control.into()).unwrap();
            hears("notice", &said);
        };
        let notice = || host.query_selector(":scope > [data-site-failure]").unwrap();
        let button = |label: &str| -> HtmlElement {
            let buttons = notice().unwrap().query_selector_all("button").unwrap();
            let mut buttons = (0..buttons.length()).map(|at| buttons.get(at).unwrap());
            let found = buttons.find(|button| button.text_content().as_deref() == Some(label));
            found.expect(label).dyn_into().unwrap()
        };
        let frame_shown = || {
            let frame = host.query_selector("iframe").unwrap().unwrap();
            let frame: HtmlElement = frame.dyn_into().unwrap();
            frame.style().get_property_value("display").unwrap() != "none"
        };

        waits_for("earlier-release");
        boot::sleep(CLAIM_RETRY_MS + 500).await;
        let said = notice().unwrap().text_content().unwrap();
        assert!(said.contains(waits::EARLIER_RELEASE.message), "{said}");
        assert!(!frame_shown(), "one button is offered, and it works");

        let chosen: Rc<RefCell<Vec<String>>> = Rc::default();
        let chose = chosen.clone();
        let moved: Closure<dyn FnMut(CustomEvent)> = Closure::new(move |event: CustomEvent| {
            event.prevent_default();
            let detail: Object = event.detail().dyn_into().unwrap();
            let choice = Reflect::get(&detail, &"choice".into()).unwrap();
            chose.borrow_mut().push(choice.as_string().unwrap());
            // The second one asked for fails.
            let made = if chose.borrow().len() == 1 {
                Promise::resolve(&JsValue::from_f64(204.0))
            } else {
                Promise::reject(&js_sys::Error::new("a rule does not read"))
            };
            Reflect::set(&detail, &"result".into(), &made).unwrap();
        });
        let moved = moved.into_js_value();
        fake.container
            .add_event_listener_with_callback("tonk-move", moved.unchecked_ref())
            .unwrap();
        button(waits::MIGRATE).click();
        button(waits::MIGRATE).click();
        flush().await;
        assert_eq!(*chosen.borrow(), ["convert"], "asked once");

        // Once it is moved the stream opens with no stamp, and the site claims.
        fake.refuse_claims.set(false);
        fake.claim_body.borrow_mut().take();
        hears("reset", &js_sys::Array::new().into());
        flush().await;
        assert!(
            fake.claim_body.borrow().is_some(),
            "the page is loaded then"
        );
        assert!(notice().is_none() && frame_shown());

        // One that waits for its server is asked about by a new stream.
        waits_for("waits-for-access");
        let first = probe();
        button("Try again").click();
        flush().await;
        assert!(!first.is_connected() && probe().is_connected());
        // The new stream says anew what is waited for.
        waits_for("waits-to-send");
        button(waits::SEND).click();
        flush().await;
        assert_eq!(chosen.borrow().last().unwrap(), "send");
        let said = notice().unwrap().text_content().unwrap();
        assert!(said.contains("a rule does not read"), "{said}");
        fake.container.remove();
    }

    /// While its space waits, a site shows what is here from the branch the
    /// stream names, says above it why it can't be changed, and lets its guest
    /// reach that branch in place of its own. It returns by itself.
    #[dialog_common::test]
    async fn it_shows_what_is_here_while_its_space_waits() {
        register();
        let fake = FakeHost::install();
        let host = site("main@did:key:zReader");
        let allow = "main@did:key:zReader main@did:key:zOther";
        host.set_attribute("allow", allow).unwrap();
        fake.container.append_child(&host).expect("attach site");
        flush().await;
        let probe = |name: &str| host.query_selector(&format!(":scope > [{name}]")).unwrap();
        let hears = |method: &str, payload: &JsValue| {
            let probe = probe("data-site-heal").expect("the site watches its stamp");
            let method: Function = Reflect::get(&probe, &method.into()).unwrap().into();
            method.call2(&probe, payload, &JsValue::NULL).unwrap();
        };
        let frame = || host.query_selector("iframe").unwrap().unwrap();
        let own = frame();

        let said = Object::new();
        Reflect::set(&said, &"control".into(), &"waits-for-access".into()).unwrap();
        Reflect::set(&said, &"reads".into(), &"tonk-reading-1".into()).unwrap();
        for _ in 0..2 {
            hears("notice", &said);
            flush().await;
        }
        // One that is taken down is gone a moment later.
        boot::sleep(200).await;
        let aside: Location = "tonk-reading-1@did:key:zReader".parse().unwrap();
        assert_eq!(super::aside(&host), Some(aside.clone()));
        let reader = probe("data-site-reader").expect("it claims there");
        assert_eq!(reader.get_attribute("with"), Some(aside.to_string()));
        assert_eq!(claimant(&host), reader);
        let shown = frame();
        assert_ne!(shown, own, "the guest is another branch's");
        let says = probe("data-site-failure").expect("it says why");
        let text = says.text_content().unwrap();
        assert!(text.contains(waits::NO_ACCESS.reading), "{text}");
        assert!(says.next_element_sibling().is_some());

        // It stands apart from the page, and says what became of a change.
        assert!(host.has_attribute("data-site-bar"));
        for _ in 0..2 {
            boot::say_unsaved(&host);
        }
        let text = says.text_content().unwrap();
        assert_eq!(text.matches(boot::UNSAVED).count(), 1, "{text}");

        let (with, reach) = read_from(
            &"main@did:key:zReader".parse().unwrap(),
            allow.parse().unwrap(),
            aside.clone(),
        );
        assert_eq!(with, aside);
        assert!(reach.permits(&aside));
        assert!(reach.permits(&"main@did:key:zOther".parse().unwrap()));
        assert!(!reach.permits(&"main@did:key:zReader".parse().unwrap()));

        hears("reset", &js_sys::Array::new().into());
        flush().await;
        assert_eq!(super::aside(&host), None);
        assert!(probe("data-site-reader").is_none() && probe("data-site-failure").is_none());
        assert!(!host.has_attribute("data-site-bar"));
        boot::say_unsaved(&host);
        assert!(
            probe("data-site-failure").is_none(),
            "it can be changed again"
        );
        boot::sleep(200).await;
        assert_ne!(frame(), shown);
        assert_eq!(claimant(&host), *host.unchecked_ref::<Element>());
        fake.container.remove();
    }

    /// While the account waits and is read from, its list of spaces says so,
    /// and its page of a space leaves that to the space.
    #[dialog_common::test]
    async fn it_leaves_the_word_to_the_space_it_opens() {
        register();
        let fake = FakeHost::install();
        let host = site("main@profile:tonk");
        host.set_attribute("path", "/").unwrap();
        fake.container.append_child(&host).expect("attach site");
        flush().await;
        let probe = host.query_selector(":scope > [data-site-heal]").unwrap();
        let probe: JsValue = probe.expect("the site watches its stamp").into();
        let said = Object::new();
        Reflect::set(&said, &"control".into(), &"waits-for-connection".into()).unwrap();
        Reflect::set(&said, &"reads".into(), &"tonk-reading-1".into()).unwrap();
        let notice: Function = Reflect::get(&probe, &"notice".into()).unwrap().into();
        let hears = || {
            notice.call2(&probe, &said, &JsValue::NULL).unwrap();
        };
        let says = || {
            let notice = host.query_selector(":scope > [data-site-failure]").unwrap();
            let notice = notice.expect("it is said");
            let text = notice.text_content().unwrap();
            assert!(text.contains(waits::ACCOUNT_NO_SERVER.reading), "{text}");
            !notice.has_attribute("hidden")
        };
        hears();
        flush().await;
        assert!(says());
        host.set_attribute("path", "/space/did:key:zOther").unwrap();
        flush().await;
        assert!(!says(), "the page of a space");
        hears();
        flush().await;
        assert!(!says(), "said again there");
        host.set_attribute("path", "/").unwrap();
        flush().await;
        assert!(says(), "the list again");
        fake.container.remove();
    }

    /// The profile's page waits for its account with the settings shut, so it
    /// offers to sign out itself, and says so where that fails.
    #[dialog_common::test]
    async fn it_offers_to_sign_out_where_the_account_waits() {
        register();
        let fake = FakeHost::install();
        fake.refuse_claims.set(true);
        let (profile, space) = (site("main@profile:tonk"), site("main@did:key:zWaits"));
        for host in [&profile, &space] {
            fake.container.append_child(host).expect("attach site");
        }
        flush().await;
        let waits_for = |host: &HtmlElement, control: &str| {
            let probe = host.query_selector(":scope > [data-site-heal]").unwrap();
            let probe: JsValue = probe.expect("the site watches its stamp").into();
            let said = Object::new();
            Reflect::set(&said, &"control".into(), &control.into()).unwrap();
            let notice: Function = Reflect::get(&probe, &"notice".into()).unwrap().into();
            notice.call2(&probe, &said, &JsValue::NULL).unwrap();
        };
        let button = |host: &HtmlElement| -> Option<HtmlElement> {
            let buttons = host.query_selector_all("[data-site-failure] > button");
            let buttons = buttons.unwrap();
            let mut buttons = (0..buttons.length()).map(|at| buttons.get(at).unwrap());
            let found =
                buttons.find(|button| button.text_content().as_deref() == Some(waits::SIGN_OUT));
            found.map(|button| button.dyn_into().unwrap())
        };
        let asked: Rc<Cell<u32>> = Rc::default();
        let count = asked.clone();
        let left: Closure<dyn FnMut(CustomEvent)> = Closure::new(move |event: CustomEvent| {
            event.prevent_default();
            count.set(count.get() + 1);
            let refused = Promise::reject(&js_sys::Error::new("not now"));
            Reflect::set(&event.detail(), &"result".into(), &refused).unwrap();
        });
        let left = left.into_js_value();
        fake.container
            .add_event_listener_with_callback("tonk-sign-out", left.unchecked_ref())
            .unwrap();
        for control in ["waits-for-access", "waits-for-connection"] {
            waits_for(&space, control);
            assert!(button(&space).is_none(), "a space signs nobody out");
            waits_for(&profile, control);
            button(&profile).expect("a way out").click();
            flush().await;
            let said = profile.query_selector("[data-site-failure]").unwrap();
            let said = said.expect("a notice").text_content().unwrap();
            assert!(said.contains("Signing out did not work"), "{said}");
        }
        assert_eq!(asked.get(), 2);
        fake.container.remove();
    }

    /// A page that is loaded after all takes back that it could not be.
    #[dialog_common::test]
    async fn it_takes_back_that_a_page_could_not_be_loaded() {
        register();
        let fake = FakeHost::install();
        let host = site("main@did:key:zLate");
        fake.container.append_child(&host).expect("attach site");
        flush().await;
        boot::fail(&host, &StateCell::default(), boot::DID_NOT_LOAD);
        let notice = || host.query_selector(":scope > [data-site-failure]").unwrap();
        assert!(notice().is_some());
        let probe = host.query_selector(":scope > [data-site-heal]").unwrap();
        let probe: JsValue = probe.unwrap().into();
        let reset: Function = Reflect::get(&probe, &"reset".into()).unwrap().into();
        let stamped = js_sys::Array::of1(&Object::new());
        reset.call2(&probe, &stamped, &JsValue::NULL).unwrap();
        assert!(notice().is_none());
        fake.container.remove();
    }

    /// A `:tonk/load` claim the worker refuses twice is shown, not left as
    /// a pulse that never ends, and the notice builds the guest again.
    #[dialog_common::test]
    async fn it_says_when_its_page_could_not_load_and_tries_again() {
        register();
        let fake = FakeHost::install();
        fake.refuse_claims.set(true);
        let host = site("main@did:key:zRefused");
        let counter = count_iframe_builds(&host);
        fake.container.append_child(&host).expect("attach site");
        flush().await;
        assert_eq!(builds(&counter), 1.0);

        // The first refusal is retried once, a second later.
        let mut notice = None;
        for _ in 0..40 {
            boot::sleep(100).await;
            notice = host.query_selector(":scope > [role=alert]").unwrap();
            if notice.is_some() {
                break;
            }
        }
        let notice = notice.expect("a refused load is shown");
        assert_eq!(
            host.get_attribute(boot::SITE_STATE).as_deref(),
            Some("failed")
        );
        assert_eq!(
            notice
                .text_content()
                .as_deref()
                .map(|t| t.contains(boot::DID_NOT_LOAD)),
            Some(true)
        );
        assert!(host.get_attribute("aria-busy").is_none());

        fake.refuse_claims.set(false);
        let button: HtmlElement = notice
            .query_selector("button")
            .unwrap()
            .expect("a way to try again")
            .dyn_into()
            .unwrap();
        button.click();
        flush().await;
        assert_eq!(builds(&counter), 2.0, "trying again builds the guest again");
        assert!(
            host.query_selector(":scope > [role=alert]")
                .unwrap()
                .is_none()
        );
        assert_eq!(
            host.get_attribute(boot::SITE_STATE).as_deref(),
            Some("booting")
        );

        host.remove();
        fake.container.remove();
    }

    #[dialog_common::test]
    fn it_paints_the_site_surface_before_the_guest_document_loads() {
        let iframe = document()
            .create_element("iframe")
            .expect("iframe")
            .dyn_into::<HtmlIFrameElement>()
            .expect("iframe cast");

        style_site_iframe(&iframe);

        let background = iframe
            .style()
            .get_property_value("background-color")
            .expect("background-color property");
        assert!(
            background.contains("--wa-color-surface-default"),
            "the visible iframe must use the parent theme while about:blank and srcdoc bootstrap; got: {background:?}"
        );
    }
}
