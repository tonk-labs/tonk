//! What a `<tonk-site>` shows while its guest starts, and when it cannot.
//!
//! A guest frame paints only the site's surface colour until the guest
//! answers the bridge handshake, and before this a failed `:tonk/load`
//! claim was only logged, so the guest's quiet pulse ran forever. Both
//! now say what is happening:
//!
//! - **booting**: from the moment a guest frame is built until the guest
//!   answers (`tonk:guest-ready`), the frame pulses and the site is
//!   `aria-busy`. A re-route inside a live guest boots nothing and shows
//!   nothing.
//! - **failed**: a guest that has not answered within
//!   [`GUEST_BOOT_LIMIT_MS`], or a `:tonk/load` claim that fails twice,
//!   replaces the frame with a short notice and a button that builds the
//!   guest again.
//! - **waiting**: the space has to be moved to this release and waits for
//!   something first ([`Waits`]). The same place says what for, and offers
//!   what a person can do. A space's own page may not choose that, so the
//!   buttons stand here, outside of the guest.
//!
//! The state is reflected as `data-site-state` (`booting`, `ready`,
//! `failed`, `waiting`) so an embedder can style it.

use js_sys::{Function, Reflect};
use tonk_host::Move;
use tonk_host::waits::{self, Waits};
use wasm_bindgen::closure::Closure;
use wasm_bindgen::{JsCast, JsValue};
use web_sys::{Element, HtmlElement, window};

use tonk_host::{bridge, consumer};
use wasm_bindgen_futures::spawn_local;

use super::{StateCell, Trigger, resolve_and_render, teardown};

/// The attribute that reflects where the guest is.
pub(super) const SITE_STATE: &str = "data-site-state";

/// The state of a site whose space waits to be moved.
pub(super) const WAITING: &str = "waiting";

/// Marks the notice a failed or waiting site shows in place of its frame.
const FAILURE_ATTR: &str = "data-site-failure";

/// The property that holds the running pulse on a booting frame.
const PULSE_PROP: &str = "__tonkBootPulse";

/// How long a guest may take to answer the handshake before the site says
/// it did not start. The guest fetches nothing on its own (its runtime
/// comes from this page), so one that has not answered by then is stuck,
/// not slow.
pub(super) const GUEST_BOOT_LIMIT_MS: i32 = 15_000;

/// Words for a guest that did not answer in time.
pub(super) const DID_NOT_START: &str = "This page did not start.";

/// Words for a space that a person had moved, and that could not be.
const NOT_MOVED: &str = "This space could not be migrated";

/// Words for a person who chose to sign out and could not.
const NOT_SIGNED_OUT: &str = "Signing out did not work.";

/// Words for a `:tonk/load` claim that failed.
pub(super) const DID_NOT_LOAD: &str = "This page could not be loaded.";

/// A guest frame was just built for `host`: show that it is starting, and
/// give up on it after [`GUEST_BOOT_LIMIT_MS`].
pub(super) fn begin(host: &HtmlElement, cell: &StateCell) {
    remove_failure(host);
    let _ = host.set_attribute(SITE_STATE, "booting");
    let _ = host.set_attribute("aria-busy", "true");
    let Some(frame) = current_frame(cell) else {
        return;
    };
    pulse(&frame);
    watch_boot(host.clone(), cell.clone(), frame);
}

/// Fail the boot of `frame` if it has not answered within
/// [`GUEST_BOOT_LIMIT_MS`]. A hidden page may not run the guest at all, so
/// the limit only counts while the page is visible: a check that lands on
/// a hidden page looks again a limit later.
fn watch_boot(host: HtmlElement, cell: StateCell, frame: Element) {
    let expired = Closure::once_into_js(move || {
        let still_booting = host.get_attribute(SITE_STATE).as_deref() == Some("booting");
        let same_frame = current_frame(&cell).is_some_and(|current| current == frame);
        if !host.is_connected() || !still_booting || !same_frame {
            return;
        }
        let hidden = window()
            .and_then(|w| w.document())
            .is_some_and(|document| document.hidden());
        if hidden {
            watch_boot(host, cell, frame);
        } else {
            fail(&host, &cell, DID_NOT_START);
        }
    });
    if let Some(win) = window() {
        let _ = win.set_timeout_with_callback_and_timeout_and_arguments_0(
            expired.unchecked_ref(),
            GUEST_BOOT_LIMIT_MS,
        );
    }
}

/// The guest behind `host` answered the handshake.
pub(super) fn ready(host: &Element) {
    // Something may have been said of the site since its frame was built, and
    // the frame before it goes a moment later. The guest has started all the
    // same.
    let children = host.children();
    for index in 0..children.length() {
        let child = children.item(index);
        if let Some(frame) = child.filter(|child| child.tag_name() == "IFRAME") {
            stop_pulse(&frame);
        }
    }
    if host.get_attribute(SITE_STATE).as_deref() != Some("booting") {
        return;
    }
    let _ = host.set_attribute(SITE_STATE, "ready");
    let _ = host.remove_attribute("aria-busy");
}

/// Show that the site could not load, with a way to build the guest again.
pub(super) fn fail(host: &HtmlElement, cell: &StateCell, message: &str) {
    tonk_common::diagnostics::count(tonk_common::diagnostics::names::SITE_LOAD_FAILED);
    let Some(notice) = replace_frame(host, cell, "failed", None, message) else {
        return;
    };
    if message == DID_NOT_LOAD {
        let _ = notice.set_attribute(FAILURE_ATTR, "load");
    }
    let _ = notice.set_attribute("role", "alert");
    add_button(&notice, "try again", Look::Main, again(host, cell));
}

/// Show what the space waits for before it can be drawn, and what a person
/// can do about it. `ask` has the worker try again.
pub(super) fn wait(
    host: &HtmlElement,
    cell: &StateCell,
    waits: &'static Waits,
    ask: impl Fn() + Clone + 'static,
) {
    let title = Some(waits.title);
    let Some(notice) = replace_frame(host, cell, WAITING, title, waits.message) else {
        return;
    };
    let _ = notice.set_attribute("role", "status");
    let cell = cell.clone();
    let failed = move |host: &HtmlElement, message: &str| fail(host, &cell, message);
    add_choices(host, &notice, waits, false, ask, failed);
}

/// Show how far the move of the space has come: `step` is the one that runs,
/// as the worker names it. `title` says what is moved.
pub(super) fn moving(host: &HtmlElement, cell: &StateCell, title: &str, step: &str) {
    let Some(at) = waits::STEPS.iter().position(|(name, _)| *name == step) else {
        return;
    };
    let shown = format!(":scope > [{FAILURE_ATTR}][{STEPS_ATTR}]");
    let list = match host.query_selector(&shown).ok().flatten() {
        Some(notice) => notice.query_selector("ol").ok().flatten(),
        None => replace_frame(host, cell, WAITING, Some(title), waits::STEPS_MESSAGE)
            .and_then(|notice| add_steps(&notice)),
    };
    let Some(list) = list else { return };
    let items = list.children();
    for index in 0..items.length() {
        let Some(item) = items.item(index) else {
            continue;
        };
        let index = index as usize;
        let (mark, state) = match index.cmp(&at) {
            std::cmp::Ordering::Less => ("✓", "done"),
            std::cmp::Ordering::Equal => ("●", "running"),
            std::cmp::Ordering::Greater => ("○", "to do"),
        };
        let _ = match state {
            "running" => item.set_attribute("aria-current", "step"),
            _ => item.remove_attribute("aria-current"),
        };
        let _ = item.set_attribute("data-step", state);
        let weight = if state == "running" { "600" } else { "400" };
        let faint = if state == "to do" { "0.6" } else { "1" };
        let style = format!(
            "display:flex;gap:10px;margin:0;padding:0;font-weight:{weight};opacity:{faint};"
        );
        let _ = item.set_attribute("style", &style);
        if let Some(sign) = item.first_element_child() {
            sign.set_text_content(Some(mark));
            stop_pulse(&sign);
            if state == "running" {
                pulse(&sign);
            }
        }
    }
}

/// Marks the notice that shows the steps of a move.
const STEPS_ATTR: &str = "data-site-steps";

/// Put the list of the steps into `notice`, above what it explains.
fn add_steps(notice: &Element) -> Option<Element> {
    let _ = notice.set_attribute(STEPS_ATTR, "");
    let _ = notice.set_attribute("role", "status");
    let document = window()?.document()?;
    let list = document.create_element("ol").ok()?;
    let style = "list-style:none;margin:0;padding:0;display:grid;gap:8px;";
    let _ = list.set_attribute("style", style);
    for (_, label) in waits::STEPS {
        let item = document.create_element("li").ok()?;
        let sign = document.create_element("span").ok()?;
        let _ = sign.set_attribute("aria-hidden", "true");
        let _ = sign.set_attribute("style", "flex:none;width:1.2em;text-align:center;");
        let said = document.create_element("span").ok()?;
        said.set_text_content(Some(label));
        let _ = item.append_child(&sign);
        let _ = item.append_child(&said);
        let _ = list.append_child(&item);
    }
    let text = notice.query_selector("p").ok().flatten();
    let _ = notice.insert_before(&list, text.as_ref().map(AsRef::as_ref));
    Some(list)
}

/// Add to `notice` the buttons for what a person can do about what the space
/// waits for. `ask` has the worker try again, and `failed` says why a move
/// they chose was not made. `reads` is whether the space is shown below.
fn add_choices(
    host: &HtmlElement,
    notice: &Element,
    waits: &'static Waits,
    reads: bool,
    ask: impl Fn() + Clone + 'static,
    failed: impl Fn(&HtmlElement, &str) + Clone + 'static,
) {
    for (index, &(label, choice)) in waits.choices.iter().enumerate() {
        // What is read already is not offered again.
        if reads && choice == Some(Move::Read) {
            continue;
        }
        let look = if index == 0 { Look::Main } else { Look::Other };
        let Some(choice) = choice else {
            let (ask, shown) = (ask.clone(), notice.clone());
            add_button(notice, label, look, move || {
                set_busy(&shown);
                ask();
            });
            continue;
        };
        let (host, failed, shown) = (host.clone(), failed.clone(), notice.clone());
        add_button(notice, label, look, move || {
            let (host, failed) = (host.clone(), failed.clone());
            // One press is enough, and the move takes a moment. The stream
            // says when it is made.
            set_busy(&shown);
            spawn_local(async move {
                if let Err(error) = consumer::move_space(&host, choice).await {
                    tonk_common::log!("tonk-site: the space was not moved: {error:?}");
                    if host.is_connected() {
                        failed(&host, &format!("{NOT_MOVED}: {}", error.message));
                    }
                }
            });
        });
    }
    // A site in a guest is of a page that may be anybody's.
    if waits.signs_out && bridge::context_field("origin").is_none() {
        let (host, shown) = (host.clone(), notice.clone());
        add_button(notice, waits::SIGN_OUT, Look::Other, move || {
            let (host, failed) = (host.clone(), failed.clone());
            set_busy(&shown);
            spawn_local(async move {
                if let Err(error) = consumer::sign_out(&host).await {
                    tonk_common::log!("tonk-site: signing out failed: {error:?}");
                    if host.is_connected() {
                        failed(&host, NOT_SIGNED_OUT);
                    }
                }
            });
        });
    }
}

/// Say above the guest, which shows what is here, why it can't be changed and
/// what a person can do about it. `ask` has the worker try again.
pub(super) fn read(host: &HtmlElement, waits: &'static Waits, ask: impl Fn() + Clone + 'static) {
    remove_failure(host);
    let Some(notice) = notice(Some(waits.title), waits.reading) else {
        return;
    };
    // `styles.css` sets it apart from the page, which is anybody's and may
    // look like it.
    let _ = notice.remove_attribute("style");
    let _ = notice.set_attribute("class", BAR_CLASS);
    let _ = host.set_attribute(BAR_ATTR, "");
    let _ = notice.set_attribute("role", "status");
    add_choices(host, &notice, waits, true, ask, |host, message| {
        if let Ok(Some(text)) = host.query_selector(&format!(
            ":scope > [{FAILURE_ATTR}] > p:not([{UNSAVED_ATTR}])"
        )) {
            text.set_text_content(Some(message));
        }
    });
    let _ = host.insert_before(&notice, host.first_child().as_ref());
}

/// The class of the word above a site that is only read.
const BAR_CLASS: &str = "tonk-site-bar";

/// Marks a site that has that word above its guest.
const BAR_ATTR: &str = "data-site-bar";

/// Marks what the word says of a change that was not saved.
const UNSAVED_ATTR: &str = "data-site-unsaved";

/// What it says.
pub(super) const UNSAVED: &str = "This was not saved. You can only read here for now.";

/// The guest of `host` sent a change that was refused. Where the site is only
/// read, and a person did something just now, they are told.
pub(crate) fn refused(host: &Element) {
    let lately = Function::new_no_args("return navigator.userActivation?.isActive ?? true;");
    let lately = lately.call0(&JsValue::NULL);
    if lately.is_ok_and(|lately| lately.is_truthy()) {
        say_unsaved(host);
    }
}

/// Say in the word above a site that is only read that a change was not saved.
pub(super) fn say_unsaved(host: &Element) {
    let bar = host.query_selector(&format!(":scope > .{BAR_CLASS}:not([hidden])"));
    let Ok(Some(bar)) = bar else { return };
    if let Ok(Some(said)) = bar.query_selector(&format!("[{UNSAVED_ATTR}]")) {
        said.remove();
    }
    let document = window().and_then(|window| window.document());
    let Some(Ok(said)) = document.map(|document| document.create_element("p")) else {
        return;
    };
    let _ = said.set_attribute(UNSAVED_ATTR, "");
    let _ = said.set_attribute("role", "alert");
    said.set_text_content(Some(UNSAVED));
    let _ = bar.insert_before(&said, bar.first_child().as_ref());
}

/// The branch behind `host` answers again: what was said of its wait goes,
/// and the guest is shown. So does the word that the page could not be
/// `loaded`, once it is.
pub(super) fn answered(host: &HtmlElement, cell: &StateCell, loaded: bool) {
    let waited = host.get_attribute(SITE_STATE).as_deref() == Some(WAITING);
    let unloaded = format!(":scope > [{FAILURE_ATTR}=load]");
    let unloaded = || host.query_selector(&unloaded).ok().flatten().is_some();
    if !waited && !(loaded && unloaded()) {
        return;
    }
    remove_failure(host);
    let _ = host.set_attribute(SITE_STATE, "ready");
    if let Some(frame) = current_frame(cell) {
        let _ = Reflect::set(&frame, &"hidden".into(), &JsValue::FALSE);
        if let Some(frame) = frame.dyn_ref::<HtmlElement>() {
            let _ = frame.style().remove_property("display");
        }
    }
}

/// What builds the guest again.
fn again(host: &HtmlElement, cell: &StateCell) -> impl FnMut() + 'static {
    let (host, cell) = (host.clone(), cell.clone());
    move || {
        remove_failure(&host);
        teardown(&cell);
        resolve_and_render(&host, cell.clone(), Trigger::Retry);
    }
}

/// Put a notice in the place of the guest's frame, and `state` on the site.
fn replace_frame(
    host: &HtmlElement,
    cell: &StateCell,
    state: &str,
    title: Option<&str>,
    message: &str,
) -> Option<Element> {
    let _ = host.set_attribute(SITE_STATE, state);
    let _ = host.remove_attribute("aria-busy");
    if let Some(frame) = current_frame(cell) {
        stop_pulse(&frame);
        let _ = Reflect::set(&frame, &"hidden".into(), &JsValue::TRUE);
        if let Some(frame) = frame.dyn_ref::<HtmlElement>() {
            let _ = frame.style().set_property("display", "none");
        }
    }
    remove_failure(host);
    let notice = notice(title, message)?;
    fill(&notice);
    let _ = host.insert_before(&notice, host.first_child().as_ref());
    Some(notice)
}

/// How much a button of a notice stands out.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Look {
    /// What a person most likely wants.
    Main,
    /// What they can do instead.
    Other,
}

fn add_button(notice: &Element, label: &str, look: Look, pressed: impl FnMut() + 'static) {
    let document = window().and_then(|window| window.document());
    let Some(Ok(button)) = document.map(|document| document.create_element("button")) else {
        return;
    };
    let _ = button.set_attribute("type", "button");
    button.set_text_content(Some(label));
    if look == Look::Other {
        let style = "background:transparent;color:inherit;border:1px solid currentColor;";
        let _ = button.set_attribute("style", style);
    }
    let pressed = Closure::<dyn FnMut()>::new(pressed);
    let _ = button.add_event_listener_with_callback("click", pressed.as_ref().unchecked_ref());
    pressed.forget();
    let _ = notice.append_child(&button);
}

/// Have no button of `notice` pressed again.
fn set_busy(notice: &Element) {
    let _ = notice.set_attribute("aria-busy", "true");
    let mut next = notice.first_element_child();
    while let Some(child) = next {
        if child.tag_name().eq_ignore_ascii_case("button") {
            let _ = child.set_attribute("disabled", "");
        }
        next = child.next_element_sibling();
    }
}

/// Have `notice` take the place of the page, with what it says in the middle.
fn fill(notice: &Element) {
    let Some(style) = notice.dyn_ref::<HtmlElement>().map(HtmlElement::style) else {
        return;
    };
    for (name, value) in [
        ("box-sizing", "border-box"),
        ("width", "100%"),
        ("height", "100dvh"),
        ("min-height", "0"),
        ("flex", "1 1 auto"),
        ("overflow", "auto"),
        ("justify-content", "safe center"),
        ("padding", "24px max(24px, calc(50% - 30ch))"),
    ] {
        let _ = style.set_property(name, value);
    }
}

fn notice(title: Option<&str>, message: &str) -> Option<Element> {
    let document = window()?.document()?;
    let notice = document.create_element("div").ok()?;
    let _ = notice.set_attribute(FAILURE_ATTR, "");
    let _ = notice.set_attribute(
        "style",
        "display:flex;flex-direction:column;align-items:flex-start;gap:12px;\
         padding:24px;color:var(--wa-color-text-normal, inherit);\
         font:inherit;",
    );
    if let Some(title) = title {
        let heading = document.create_element("strong").ok()?;
        heading.set_text_content(Some(title));
        let _ = notice.append_child(&heading);
    }
    let text = document.create_element("p").ok()?;
    let _ = text.set_attribute("style", "margin:0;max-width:60ch;");
    text.set_text_content(Some(message));
    let _ = notice.append_child(&text);
    Some(notice)
}

pub(super) fn remove_failure(host: &HtmlElement) {
    let _ = host.remove_attribute(BAR_ATTR);
    if let Ok(Some(notice)) = host.query_selector(&format!(":scope > [{FAILURE_ATTR}]")) {
        notice.remove();
    }
}

/// Hide the word above the guest, or show it again.
pub(super) fn hide_failure(host: &Element, hides: bool) {
    if let Ok(Some(notice)) = host.query_selector(&format!(":scope > [{FAILURE_ATTR}]")) {
        let _ = notice.toggle_attribute_with_force("hidden", hides);
        if notice.class_list().contains(BAR_CLASS) {
            let _ = host.toggle_attribute_with_force(BAR_ATTR, !hides);
            return;
        }
        // Its own style would show it.
        if let Some(notice) = notice.dyn_ref::<HtmlElement>() {
            let display = if hides { "none" } else { "flex" };
            let _ = notice.style().set_property("display", display);
        }
    }
}

fn current_frame(cell: &StateCell) -> Option<Element> {
    let state = cell.borrow().clone()?;
    let frame = state.borrow().iframe.clone()?;
    Some(frame.into())
}

/// Pulse the frame's surface while the guest starts, unless the reader
/// asked for less motion.
fn pulse(frame: &Element) {
    let start = Function::new_with_args(
        "frame",
        "if (typeof frame.animate !== 'function') return null;\
         if (globalThis.matchMedia && matchMedia('(prefers-reduced-motion: reduce)').matches) return null;\
         return frame.animate([{opacity: 1}, {opacity: 0.6}],\
           {duration: 1000, delay: 400, iterations: Infinity, direction: 'alternate', easing: 'ease-in-out'});",
    );
    if let Ok(animation) = start.call1(&JsValue::NULL, frame) {
        let _ = Reflect::set(frame, &PULSE_PROP.into(), &animation);
    }
}

fn stop_pulse(frame: &Element) {
    let Ok(animation) = Reflect::get(frame, &PULSE_PROP.into()) else {
        return;
    };
    if animation.is_object()
        && let Ok(cancel) = Reflect::get(&animation, &"cancel".into())
        && let Ok(cancel) = cancel.dyn_into::<Function>()
    {
        let _ = cancel.call0(&animation);
    }
    let _ = Reflect::set(frame, &PULSE_PROP.into(), &JsValue::NULL);
}

/// Answer every guest handshake in this document: the bridge dispatches
/// `tonk:guest-ready` on the site that owns the guest. Installed once per
/// realm.
pub(super) fn install_ready_listener() {
    thread_local! {
        static INSTALLED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }
    if INSTALLED.with(|installed| installed.replace(true)) {
        return;
    }
    let Some(document) = window().and_then(|w| w.document()) else {
        return;
    };
    let on_ready = Closure::<dyn FnMut(web_sys::Event)>::new(|event: web_sys::Event| {
        let Some(target) = event.target().and_then(|t| t.dyn_into::<Element>().ok()) else {
            return;
        };
        if target.tag_name().eq_ignore_ascii_case("tonk-site") {
            ready(&target);
        }
    });
    let _ = document
        .add_event_listener_with_callback("tonk:guest-ready", on_ready.as_ref().unchecked_ref());
    on_ready.forget();
}

/// Wait `ms` milliseconds on the page's timer.
pub(super) async fn sleep(ms: i32) {
    let promise = js_sys::Promise::new(&mut |resolve, _reject| {
        if let Some(win) = window() {
            let _ = win.set_timeout_with_callback_and_timeout_and_arguments_0(&resolve, ms);
        }
    });
    let _ = wasm_bindgen_futures::JsFuture::from(promise).await;
}
