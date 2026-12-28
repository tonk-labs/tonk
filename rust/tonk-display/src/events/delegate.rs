//! Host-level event delegation.
//!
//! A `Delegate` owns per-event-type JS listeners installed on the
//! `<tonk-display>` host element. On fire, it walks up from
//! `event.target` to the closest `[data-on<event>]`-bearing
//! ancestor, looks up that attribute's value (the concept name),
//! resolves the cached descriptor, builds a `TransactRequest`
//! body via [`super::extract::build_transact_body`], and
//! dispatches a `tonk-claim` event on the host element. The host
//! routes the claim to `/transact` against the ambient
//! `(space, branch)` context.
//!
//! Listeners stay attached for the lifetime of the host element.
//! When the host's children re-render incrementally (existing
//! tonk-display behaviour), the delegation listener keeps working
//! because it lives on the host, not on the buttons.
//!
//! Descriptors for every distinct concept-name in the template
//! are resolved up-front at mount time, so the click handler is
//! synchronous — no async hop to fetch a schema on each click.

use std::collections::HashMap;
use std::rc::Rc;

use serde_json::Value;
use tonk_host::consumer as host_consumer;
use wasm_bindgen::JsCast;
use wasm_bindgen::closure::Closure;
use wasm_bindgen_futures::spawn_local;
use web_sys::{Element, Event};

use super::binding;
use super::extract::build_transact_body;
use tonk_template::event::EventTable;

/// Concept name → pre-parsed descriptor. Built once at mount time
/// from the worker's phase-1 results; each click reads from this
/// map directly, no per-click JSON parse.
pub type Descriptors = HashMap<String, Value>;

/// Per-listener pair: the event-type name and the JS-side closure
/// whose lifetime owns its memory.
type ListenerEntry = (String, Closure<dyn FnMut(Event)>);

/// One installed delegation listener on the host, paired with the
/// `Closure` that owns its JS-side memory.
pub struct Delegate {
    /// The host the listeners are attached to. We need it on
    /// drop to remove the listeners.
    host: Element,
    /// One `(event_type, closure)` per registered event type.
    /// Dropped on `Delegate::drop`, which also calls
    /// `removeEventListener`.
    listeners: Vec<ListenerEntry>,
    /// The resolved declarations, retained so something other than a
    /// fired event can ask what an `on:<name>` binding listens for.
    /// Introspection needs it: the attribute names a declaration, and
    /// only the table says which platform event that declaration
    /// reads — or that it resolved to nothing and is inert.
    table: Rc<EventTable>,
}

impl Delegate {
    /// Install delegation listeners on `host` for every event
    /// type in `event_types`. `descriptors` maps a concept name to
    /// its pre-parsed descriptor (the caller parsed the worker's
    /// phase-1 JSON once at mount time so the click handler avoids
    /// the parse cost on every fire). Claims dispatch as `tonk-claim`
    /// events on `host`; the `<tonk-host>` ancestor routes them to
    /// `/transact` against the ambient `(space, branch)`.
    ///
    /// Returns a `Delegate` value whose `Drop` impl removes the
    /// listeners. Store it on the renderer's state so listeners
    /// outlive the renderer-managed children.
    pub fn install(
        host: Element,
        event_types: impl IntoIterator<Item = String>,
        descriptors: Descriptors,
        table: EventTable,
    ) -> Self {
        let descriptors = Rc::new(descriptors);
        let table = Rc::new(table);
        let mut listeners: Vec<ListenerEntry> = Vec::new();

        // One listener per distinct platform event type across both
        // forms. The `on:` set comes from the resolved declarations
        // rather than from attribute names, which is what lets two
        // declarations read the same event differently.
        let mut types: std::collections::BTreeSet<String> = event_types.into_iter().collect();
        types.extend(table.event_types());

        for event_type in types {
            let descriptors = Rc::clone(&descriptors);
            let table = Rc::clone(&table);
            let attr_name = format!("data-on{event_type}");
            let fired_type = event_type.clone();
            let host_for_handler = host.clone();
            let closure = Closure::wrap(Box::new(move |event: Event| {
                handle_event(
                    &event,
                    &attr_name,
                    &fired_type,
                    descriptors.as_ref(),
                    table.as_ref(),
                    &host_for_handler,
                );
            }) as Box<dyn FnMut(Event)>);
            let _ = host
                .add_event_listener_with_callback(&event_type, closure.as_ref().unchecked_ref());
            listeners.push((event_type, closure));
        }

        Self {
            host,
            listeners,
            table,
        }
    }

    /// The resolved event declarations behind this delegate's
    /// `on:<name>` bindings.
    pub fn table(&self) -> &EventTable {
        &self.table
    }
}

impl Drop for Delegate {
    fn drop(&mut self) {
        for (event_type, closure) in self.listeners.drain(..) {
            let _ = self
                .host
                .remove_event_listener_with_callback(&event_type, closure.as_ref().unchecked_ref());
            // `closure` is moved out and dropped here; the
            // JS-side wrapper releases its references.
        }
    }
}

/// One event fire. Walk up from `event.target` collecting every
/// ancestor that carries the `data-on<event>` attribute (up to and
/// including the host). Try each in innermost-first order; the
/// first one that resolves to a complete, well-typed transact body
/// wins and posts. Bindings whose concept isn't in the descriptors
/// map or whose `dom.event*` fields fail to project fall through
/// to the next ancestor, so a typo or a missing `data-*` on the
/// inner binding doesn't swallow an outer binding's click. Action
/// side effects (`preventDefault`, `stopPropagation`) only fire for
/// the binding that wins, because `build_transact_body` queues them
/// and applies them only after the body is known-good.
fn handle_event(
    event: &Event,
    attr_name: &str,
    event_type: &str,
    descriptors: &Descriptors,
    table: &EventTable,
    host: &Element,
) {
    // The `on:<name>` form is tried first, then the legacy
    // `on<event>=` form. An element can carry either; nothing carries
    // both for one event type, so the order only decides which wins in
    // a half-migrated template — and preferring the new form is what
    // makes migrating one element at a time observable.
    let body = binding::resolve_binding(event, event_type, table, descriptors, host)
        .or_else(|| resolve_actionable_binding(event, attr_name, descriptors, host));
    let Some(body) = body else {
        return;
    };
    let request_js = match serde_wasm_bindgen::to_value(&body) {
        Ok(v) => v,
        Err(e) => {
            log_error(format!("event handler: serialize body: {e}"));
            return;
        }
    };
    let overlay = Overlay::of(event);
    if overlay.as_ref().is_some_and(Overlay::saving) {
        return;
    }
    if let Some(overlay) = &overlay {
        overlay.begin();
    }
    let notice = Notice::of(event, host);
    let host = host.clone();
    spawn_local(async move {
        let answer = host_consumer::claim(&host, &request_js).await;
        if let Some(overlay) = &overlay {
            overlay.end();
        }
        notice.clear();
        match answer {
            Ok(_) => {
                if let Some(overlay) = overlay {
                    overlay.dismiss();
                }
            }
            Err(e) => {
                log_error(format!("event handler: tonk-claim: {}", e.message));
                notice.show();
            }
        }
    });
}

/// Marks an element whose save is not answered yet.
const SAVING_ATTR: &str = "data-saving";

/// Marks the callout that says a save was refused.
const REFUSED_ATTR: &str = "data-tonk-display-refused";

/// Opt-in overlay dismissal on the winning binding's event, once its claim
/// has landed: a refused one leaves the overlay open and its fields as they
/// are. The delegate only runs on events the browser actually dispatched, so
/// on a `submit` this follows native constraint validation: closing on a
/// valid submit, never on an attempt a `required` field rejected.
/// `event.target()` is the `<form>` for a `submit` and the activated
/// element otherwise, so `closest` finds the marker either way. Two
/// markers, each a no-op unless present:
/// - `[data-close-dialog]` closes the element's nearest `<wa-dialog>`
///   (Web Awesome's `open` property → its animated close).
/// - `[data-close-radio="<id>"]` checks the radio with that id — used to
///   select the "closed" state of a CSS-radio-group overlay, which both
///   hides it and (since the other states deselect) resets its paging.
///   When the marked element is itself a `<form>`, its fields are also
///   reset so the next open starts blank.
struct Overlay {
    /// The element marked `[data-close-dialog]`, if any.
    dialog: Option<Element>,
    /// The element marked `[data-close-radio]`, if any.
    radio: Option<Element>,
    /// What the form marked `[data-close-radio]` held when it was submitted.
    submitted: Option<String>,
}

impl Overlay {
    /// The overlay `event` would close, read while the event is dispatched.
    fn of(event: &Event) -> Option<Self> {
        let target = event.target()?.dyn_into::<Element>().ok()?;
        let dialog = closest(&target, "[data-close-dialog]");
        let radio = closest(&target, "[data-close-radio]");
        if dialog.is_none() && radio.is_none() {
            return None;
        }
        let submitted = radio.as_ref().and_then(fields);
        Some(Self {
            dialog,
            radio,
            submitted,
        })
    }

    fn marked(&self) -> impl Iterator<Item = &Element> {
        self.dialog.iter().chain(&self.radio)
    }

    /// Whether an earlier save from here is still waiting for its answer.
    fn saving(&self) -> bool {
        self.marked()
            .any(|marked| marked.has_attribute(SAVING_ATTR))
    }

    fn begin(&self) {
        for marked in self.marked() {
            let _ = marked.set_attribute(SAVING_ATTR, "");
        }
    }

    fn end(&self) {
        for marked in self.marked() {
            let _ = marked.remove_attribute(SAVING_ATTR);
        }
    }

    fn dismiss(self) {
        // What was typed while the save was on its way is not in it: the
        // overlay stays open on that text.
        if self.submitted != self.radio.as_ref().and_then(fields) {
            return;
        }
        if let Some(dialog) = self.dialog.and_then(|marked| closest(&marked, "wa-dialog")) {
            let _ = js_sys::Reflect::set(
                dialog.as_ref(),
                &wasm_bindgen::JsValue::from_str("open"),
                &wasm_bindgen::JsValue::FALSE,
            );
        }
        if let Some(marked) = self.radio
            && let Some(id) = marked.get_attribute("data-close-radio")
            && let Some(doc) = marked.owner_document()
            && let Some(radio) = doc.get_element_by_id(&id)
        {
            let _ = js_sys::Reflect::set(
                radio.as_ref(),
                &wasm_bindgen::JsValue::from_str("checked"),
                &wasm_bindgen::JsValue::TRUE,
            );
            if let Some(form) = marked.dyn_ref::<web_sys::HtmlFormElement>() {
                form.reset();
            }
        }
    }
}

/// The text of every field of `element`, where it is a form.
fn fields(element: &Element) -> Option<String> {
    let form = element.dyn_ref::<web_sys::HtmlFormElement>()?;
    let data = web_sys::FormData::new_with_form(form).ok()?;
    let entries = js_sys::Array::from(&data);
    js_sys::JSON::stringify(&entries).ok()?.as_string()
}

/// Where a refused save is shown: in the form it came from, so that it is
/// seen where the form lies in an open dialog, and otherwise in the view.
struct Notice {
    place: Element,
}

impl Notice {
    fn of(event: &Event, host: &Element) -> Self {
        let place = event
            .target()
            .and_then(|target| target.dyn_into::<Element>().ok())
            .and_then(|target| closest(&target, "form"))
            .filter(|form| host.contains(Some(form)))
            .unwrap_or_else(|| host.clone());
        Self { place }
    }

    /// Take away what an earlier refusal left here.
    fn clear(&self) {
        let mark = format!(":scope > [{REFUSED_ATTR}]");
        while let Ok(Some(callout)) = self.place.query_selector(&mark) {
            callout.remove();
        }
    }

    fn show(&self) {
        let Some(document) = self.place.owner_document() else {
            return;
        };
        let Ok(callout) = document.create_element("wa-callout") else {
            return;
        };
        let _ = callout.set_attribute("variant", "danger");
        let _ = callout.set_attribute("role", "alert");
        let _ = callout.set_attribute(REFUSED_ATTR, "");
        callout.set_text_content(Some(if self.place.tag_name() == "FORM" {
            "This was not saved. What you typed is still here. Please try again."
        } else {
            "This change was not saved. Please try again."
        }));
        let _ = self.place.append_child(&callout);
    }
}

/// Walk ancestors of `event.target` in innermost-first order,
/// trying each one that matches `[data-on<event>]`. Returns the
/// first transact body that builds cleanly. Skips bindings whose
/// concept isn't in `descriptors`, whose descriptor can't build a
/// body, or whose `dom.event*` fields fail to project. Stops once
/// `closest` walks past `host`.
///
/// Action side effects only fire for the binding that wins, because
/// `build_transact_body` queues actions and applies them only after
/// the body is known-good.
pub(super) fn resolve_actionable_binding(
    event: &Event,
    attr_name: &str,
    descriptors: &Descriptors,
    host: &Element,
) -> Option<serde_json::Value> {
    let target_el = event.target()?.dyn_ref::<Element>()?.clone();
    let selector = format!("[{attr_name}]");

    let mut cursor: Option<Element> = Some(target_el);
    while let Some(current) = cursor {
        let bound = closest(&current, &selector)?;
        // Bindings outside the host belong to a different view or
        // to nothing at all — `Node::contains` includes equality,
        // so the host itself counts as in-scope.
        if !host.contains(Some(bound.unchecked_ref())) {
            return None;
        }
        if let Some(body) = try_binding(attr_name, descriptors, event, &bound) {
            return Some(body);
        }
        // Move up: next iteration's `closest` starts from `bound`'s
        // parent so we skip past the binding we just tried (and
        // don't get the same answer again).
        cursor = bound.parent_element();
    }
    None
}

fn try_binding(
    attr_name: &str,
    descriptors: &Descriptors,
    event: &Event,
    bound: &Element,
) -> Option<serde_json::Value> {
    let concept = bound.get_attribute(attr_name)?;
    let descriptor = descriptors.get(&concept)?;
    // The wire body omits `this:` unless the descriptor itself
    // populates the slot from an event field. The worker derives
    // an absent `this:` from `(predicate, parameters)` so each
    // event-derived assertion gets a distinct, content-addressed
    // subject entity.
    match build_transact_body(descriptor, &concept, event, bound) {
        Ok(built) => {
            // Blank form fields are omitted, not fatal — but a rule
            // premise naming one will silently match nothing, which
            // is indistinguishable from "the event didn't fire"
            // without this breadcrumb.
            if !built.blank_fields.is_empty() {
                log_error(format!(
                    "event handler: {concept}: blank fields omitted: {} — the command still \
                     fired without them; a rule premise naming them will not match",
                    built.blank_fields.join(", "),
                ));
            }
            // The winning binding, and the only place it is known.
            // An open introspection overlay bounces the element that
            // actually posted, which is not always the one clicked:
            // dispatch walks up until a binding resolves.
            if crate::introspect::armed() {
                crate::introspect::note_dispatch(bound, &concept);
            }
            Some(built.body)
        }
        Err(e) => {
            log_error(format!("event handler: build body for {concept}: {e}"));
            None
        }
    }
}

/// `Element.closest(selector)` — walks up the parent chain until
/// it finds an element matching `selector`, or returns `None`.
fn closest(start: &Element, selector: &str) -> Option<Element> {
    start.closest(selector).ok().flatten()
}

fn log_error(message: String) {
    web_sys::console::warn_1(&wasm_bindgen::JsValue::from_str(&message));
}

#[cfg(all(test, target_arch = "wasm32", target_os = "unknown"))]
mod tests {
    use super::*;
    use js_sys::{Object, Reflect};
    use std::cell::RefCell;
    use wasm_bindgen::{JsCast, JsValue};
    use wasm_bindgen_test::wasm_bindgen_test_configure;
    use web_sys::{Event, EventInit, window};

    wasm_bindgen_test_configure!(run_in_browser);

    /// Build a click event whose `event.target` is `target_el`.
    /// Done by defining an own `target` property on the event JS
    /// object — `Reflect::get` and the web-sys getter both check
    /// own props before falling through to the readonly getter
    /// inherited from `Event.prototype`.
    fn click_event_targeting(target_el: &Element) -> Event {
        let event = Event::new_with_event_init_dict("click", &EventInit::new()).expect("Event");
        let event_js: &JsValue = event.as_ref();
        let descriptor = Object::new();
        Reflect::set(&descriptor, &JsValue::from_str("value"), target_el.as_ref()).unwrap();
        Reflect::set(
            &descriptor,
            &JsValue::from_str("configurable"),
            &JsValue::TRUE,
        )
        .unwrap();
        Reflect::set(&descriptor, &JsValue::from_str("writable"), &JsValue::TRUE).unwrap();
        Reflect::set(
            &descriptor,
            &JsValue::from_str("enumerable"),
            &JsValue::TRUE,
        )
        .unwrap();
        let _ = Object::define_property(
            event_js.unchecked_ref::<Object>(),
            &JsValue::from_str("target"),
            &descriptor,
        );
        event
    }

    /// Mount a fresh host div under `<body>` and append `markup`
    /// inside. The host is the element listeners would normally
    /// be installed on; here we just need it as the boundary the
    /// ancestor walk respects.
    fn mount(markup: &str) -> Element {
        let document = window().expect("window").document().expect("document");
        let host = document.create_element("div").expect("create host");
        host.set_inner_html(markup);
        document.body().expect("body").append_child(&host).unwrap();
        host
    }

    /// Build a [`Descriptors`] map from `(concept_name, json_text)`
    /// pairs, parsing each descriptor once just like `element.rs`
    /// does at mount.
    fn descriptors(pairs: &[(&str, &str)]) -> Descriptors {
        let mut out: Descriptors = HashMap::new();
        for (name, json_text) in pairs {
            let value: Value = serde_json::from_str(json_text).expect("descriptor parses");
            out.insert((*name).to_owned(), value);
        }
        out
    }

    /// Stands in for the installed host: records each claim and answers it
    /// when the test says so.
    struct Answers {
        waiting: Rc<RefCell<Vec<(js_sys::Function, js_sys::Function)>>>,
        listener: Closure<dyn FnMut(web_sys::CustomEvent)>,
        view: Element,
    }

    impl Answers {
        fn install(view: &Element) -> Self {
            let waiting = Rc::new(RefCell::new(Vec::new()));
            let sink = Rc::clone(&waiting);
            let listener = Closure::<dyn FnMut(web_sys::CustomEvent)>::new(
                move |event: web_sys::CustomEvent| {
                    event.prevent_default();
                    let promise = js_sys::Promise::new(&mut |accept, refuse| {
                        sink.borrow_mut().push((accept, refuse));
                    });
                    Reflect::set(&event.detail(), &"result".into(), &promise).unwrap();
                },
            );
            view.add_event_listener_with_callback("tonk-claim", listener.as_ref().unchecked_ref())
                .unwrap();
            Self {
                waiting,
                listener,
                view: view.clone(),
            }
        }

        fn waiting(&self) -> usize {
            self.waiting.borrow().len()
        }

        async fn accept(&self) {
            let (accept, _) = self.waiting.borrow_mut().remove(0);
            accept.call0(&JsValue::NULL).unwrap();
            settle().await;
        }

        async fn refuse(&self) {
            let (_, refuse) = self.waiting.borrow_mut().remove(0);
            refuse
                .call1(
                    &JsValue::NULL,
                    &JsValue::from_str("HTTP 500: commit failed"),
                )
                .unwrap();
            settle().await;
        }
    }

    impl Drop for Answers {
        fn drop(&mut self) {
            let _ = self.view.remove_event_listener_with_callback(
                "tonk-claim",
                self.listener.as_ref().unchecked_ref(),
            );
            self.view.remove();
        }
    }

    /// Let every spawned future and promise run.
    async fn settle() {
        let promise = js_sys::Promise::new(&mut |done, _| {
            window()
                .unwrap()
                .set_timeout_with_callback_and_timeout_and_arguments_0(&done, 10)
                .unwrap();
        });
        wasm_bindgen_futures::JsFuture::from(promise).await.unwrap();
    }

    /// A form that closes by its radio, with one field.
    fn form(view: &Element) -> (Delegate, web_sys::HtmlFormElement) {
        let delegate = Delegate::install(
            view.clone(),
            ["submit".to_owned()],
            descriptors(&[(
                "note",
                r#"{ "with": {
                    "note": { "the": "dom.event.current-target.dataset/note", "as": "Text", "cardinality": "one" },
                    "prevent": { "the": "dom.event.do/prevent-default" }
                } }"#,
            )]),
            EventTable::default(),
        );
        let form = view.query_selector("form").unwrap().unwrap();
        (delegate, form.unchecked_into())
    }

    const FORM: &str = r#"
        <input type="radio" name="overlay" id="closed">
        <input type="radio" name="overlay" id="opened" checked>
        <form data-onsubmit="note" data-note="n" data-close-radio="closed">
          <input name="text">
        </form>"#;

    async fn submit(form: &web_sys::HtmlFormElement) {
        let init = EventInit::new();
        init.set_bubbles(true);
        init.set_cancelable(true);
        let event = Event::new_with_event_init_dict("submit", &init).unwrap();
        form.dispatch_event(&event).unwrap();
        settle().await;
    }

    fn text(view: &Element) -> JsValue {
        let field = view.query_selector("[name=text]").unwrap().unwrap();
        Reflect::get(&field, &"value".into()).unwrap()
    }

    fn write(view: &Element, text: &str) {
        let field = view.query_selector("[name=text]").unwrap().unwrap();
        Reflect::set(&field, &"value".into(), &text.into()).unwrap();
    }

    fn closed(view: &Element) -> bool {
        let radio = view.query_selector("#closed").unwrap().unwrap();
        Reflect::get(&radio, &"checked".into()).unwrap().is_truthy()
    }

    fn refused(view: &Element) -> bool {
        view.query_selector("form [role=alert]").unwrap().is_some()
    }

    /// A refused save leaves the form open with its text and says so; the
    /// same form submitted again lands once, closes and is emptied.
    #[dialog_common::test]
    async fn it_keeps_a_form_and_its_text_when_the_save_is_refused() {
        let view = mount(FORM);
        let answers = Answers::install(&view);
        let (_delegate, form) = form(&view);
        write(&view, "a long note");

        submit(&form).await;
        answers.refuse().await;
        assert_eq!(text(&view), JsValue::from_str("a long note"));
        assert!(!closed(&view), "a refused save must not close the form");
        assert!(refused(&view), "the person is told");

        submit(&form).await;
        assert_eq!(answers.waiting(), 1, "the form can be submitted again");
        answers.accept().await;
        assert_eq!(text(&view), JsValue::from_str(""));
        assert!(closed(&view));
        assert!(!refused(&view), "the notice goes with the next answer");
    }

    /// While a save is on its way the form sends no second one, and what is
    /// typed meanwhile stays when the first lands.
    #[dialog_common::test]
    async fn it_keeps_what_is_typed_while_a_save_is_on_its_way() {
        let view = mount(FORM);
        let answers = Answers::install(&view);
        let (_delegate, form) = form(&view);
        write(&view, "first");

        submit(&form).await;
        submit(&form).await;
        assert_eq!(answers.waiting(), 1, "one save for two submits");
        write(&view, "first and more");
        answers.accept().await;
        assert_eq!(text(&view), JsValue::from_str("first and more"));
        assert!(!closed(&view));
        assert!(!refused(&view));
    }

    #[dialog_common::test]
    fn it_falls_through_when_inner_concept_is_unknown() {
        // Outer binding is the only one in `descriptors`. Inner has
        // a `data-onclick` referencing a concept we never resolved
        // at mount time; the click should still reach outer.
        let host = mount(
            r#"<div data-onclick="outer" data-counter="did:key:zOuter">
                 <span data-onclick="unknown">click</span>
               </div>"#,
        );
        let target = host.query_selector("span").unwrap().expect("span");
        let event = click_event_targeting(&target);
        let descriptors = descriptors(&[(
            "outer",
            r#"{ "with": {
                "counter": { "the": "dom.event.current-target.dataset/counter", "as": "Entity", "cardinality": "one" }
            } }"#,
        )]);
        let body = resolve_actionable_binding(&event, "data-onclick", &descriptors, &host)
            .expect("outer should resolve");
        assert_eq!(
            body["claims"][0]["application"]["parameters"]["counter"],
            serde_json::json!("did:key:zOuter"),
        );
    }

    #[dialog_common::test]
    fn it_falls_through_when_inner_field_does_not_resolve() {
        // Inner concept *is* known, but its descriptor requires a
        // `data-todo` attribute the inner element doesn't carry.
        // Outer is well-formed; outer should win.
        let host = mount(
            r#"<div data-onclick="outer" data-counter="did:key:zOuter">
                 <span data-onclick="inner">click</span>
               </div>"#,
        );
        let target = host.query_selector("span").unwrap().expect("span");
        let event = click_event_targeting(&target);
        let descriptors = descriptors(&[
            (
                "inner",
                r#"{ "with": {
                    "todo": { "the": "dom.event.current-target.dataset/todo", "as": "Entity", "cardinality": "one" }
                } }"#,
            ),
            (
                "outer",
                r#"{ "with": {
                    "counter": { "the": "dom.event.current-target.dataset/counter", "as": "Entity", "cardinality": "one" }
                } }"#,
            ),
        ]);
        let body = resolve_actionable_binding(&event, "data-onclick", &descriptors, &host)
            .expect("outer should resolve after inner unresolved-field");
        let params = &body["claims"][0]["application"]["parameters"];
        assert!(params.get("todo").is_none(), "inner field must not leak");
        assert_eq!(params["counter"], serde_json::json!("did:key:zOuter"));
    }

    #[dialog_common::test]
    fn it_picks_innermost_when_both_resolve() {
        // Inner and outer both have well-formed descriptors with
        // their required data-* present. Inner should win.
        let host = mount(
            r#"<div data-onclick="outer" data-counter="did:key:zOuter">
                 <span data-onclick="inner" data-todo="did:key:zTodo">click</span>
               </div>"#,
        );
        let target = host.query_selector("span").unwrap().expect("span");
        let event = click_event_targeting(&target);
        let descriptors = descriptors(&[
            (
                "inner",
                r#"{ "with": {
                    "todo": { "the": "dom.event.current-target.dataset/todo", "as": "Entity", "cardinality": "one" }
                } }"#,
            ),
            (
                "outer",
                r#"{ "with": {
                    "counter": { "the": "dom.event.current-target.dataset/counter", "as": "Entity", "cardinality": "one" }
                } }"#,
            ),
        ]);
        let body = resolve_actionable_binding(&event, "data-onclick", &descriptors, &host)
            .expect("inner should resolve");
        let params = &body["claims"][0]["application"]["parameters"];
        assert_eq!(params["todo"], serde_json::json!("did:key:zTodo"));
        assert!(
            params.get("counter").is_none(),
            "outer must not be consulted when inner wins",
        );
    }

    #[dialog_common::test]
    fn it_returns_none_when_no_ancestor_resolves() {
        let host = mount(
            r#"<div data-onclick="outer">
                 <span data-onclick="inner">click</span>
               </div>"#,
        );
        let target = host.query_selector("span").unwrap().expect("span");
        let event = click_event_targeting(&target);
        // Inner needs a data-todo it doesn't have; outer needs a
        // data-counter it doesn't have. Neither can resolve.
        let descriptors = descriptors(&[
            (
                "inner",
                r#"{ "with": {
                    "todo": { "the": "dom.event.current-target.dataset/todo", "as": "Entity", "cardinality": "one" }
                } }"#,
            ),
            (
                "outer",
                r#"{ "with": {
                    "counter": { "the": "dom.event.current-target.dataset/counter", "as": "Entity", "cardinality": "one" }
                } }"#,
            ),
        ]);
        assert!(
            resolve_actionable_binding(&event, "data-onclick", &descriptors, &host).is_none(),
            "no binding should resolve, fallthrough exhausts ancestors",
        );
    }

    #[dialog_common::test]
    fn it_falls_through_three_levels_with_each_binding_carrying_real_data() {
        // The shape that prompted this test:
        //   <div data-onclick=outer data-subject=...>
        //     <div data-onclick=inner data-subject=...>
        //       <span>click me</span>
        //     </div>
        //   </div>
        //
        // Both handler elements carry a real `data-subject`. Inner's
        // descriptor still fails because it requires a different
        // field (`ready`) which the inner element doesn't carry.
        // Outer's descriptor reads `subject` off its own element and
        // resolves cleanly.
        //
        // Exercises two things the simpler tests didn't:
        //  1. The click target is a non-handler descendant (`<span>`),
        //     so `closest` has to walk past it before finding inner.
        //  2. Inner *has* data on it (just not the field the
        //     descriptor wants), so the failure is a missing required
        //     field rather than a wholly-absent dataset.
        let host = mount(
            r#"<div data-onclick="report-outer" data-subject="did:key:zOuter">
                 <div data-onclick="report-inner" data-subject="did:key:zHeader">
                   <span>click me</span>
                 </div>
               </div>"#,
        );
        let target = host.query_selector("span").unwrap().expect("span");
        let event = click_event_targeting(&target);
        let descriptors = descriptors(&[
            (
                "report-inner",
                r#"{ "with": {
                    "subject": { "the": "dom.event.current-target.dataset/subject", "as": "Entity", "cardinality": "one" },
                    "ready":   { "the": "dom.event.current-target.dataset/ready",   "as": "Entity", "cardinality": "one" }
                } }"#,
            ),
            (
                "report-outer",
                r#"{ "with": {
                    "subject": { "the": "dom.event.current-target.dataset/subject", "as": "Entity", "cardinality": "one" }
                } }"#,
            ),
        ]);
        let body = resolve_actionable_binding(&event, "data-onclick", &descriptors, &host)
            .expect("outer should resolve after inner falls through on missing `ready`");
        let params = &body["claims"][0]["application"]["parameters"];
        assert_eq!(
            params["subject"],
            serde_json::json!("did:key:zOuter"),
            "outer should read its own data-subject, not inner's",
        );
        assert!(
            params.get("ready").is_none(),
            "inner's unresolved field must not leak into the posted body",
        );
    }

    #[dialog_common::test]
    fn it_does_not_apply_actions_for_a_failed_binding() {
        // Inner has both an Action (`stop-propagation`) and a Read
        // field that won't resolve. The action must NOT fire,
        // because the body fails to build and we fall through. We
        // verify by checking that the event isn't marked as
        // "propagation stopped" — `cancelBubble` reflects
        // stopPropagation() having been called.
        let host = mount(
            r#"<div data-onclick="outer" data-counter="did:key:zOuter">
                 <span data-onclick="inner">click</span>
               </div>"#,
        );
        let target = host.query_selector("span").unwrap().expect("span");
        let event = click_event_targeting(&target);
        let descriptors = descriptors(&[
            (
                "inner",
                r#"{ "with": {
                    "todo": { "the": "dom.event.current-target.dataset/todo", "as": "Entity", "cardinality": "one" },
                    "stop": { "the": "dom.event.do/stop-propagation" }
                } }"#,
            ),
            (
                "outer",
                r#"{ "with": {
                    "counter": { "the": "dom.event.current-target.dataset/counter", "as": "Entity", "cardinality": "one" }
                } }"#,
            ),
        ]);
        let _ = resolve_actionable_binding(&event, "data-onclick", &descriptors, &host)
            .expect("outer should resolve");
        // `Event::cancel_bubble` returns true iff stopPropagation
        // has been called on this event. Inner's action queued but
        // we bailed before applying it.
        assert!(
            !event.cancel_bubble(),
            "stopPropagation must not fire when the binding falls through",
        );
    }
}
