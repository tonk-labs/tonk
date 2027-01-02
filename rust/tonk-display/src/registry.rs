//! The element registry: the half that answers
//! `tonk-element-needed`.
//!
//! Two concerns, deliberately not the same one.
//!
//! **Announcing** lives in `assets/element-runtime.js`: it watches the
//! document for custom elements nobody has registered and dispatches
//! `tonk-element-needed` from each. It knows nothing about branches,
//! queries, or how a definition is found.
//!
//! **Answering** lives here: one document-level listener, installed at
//! bootstrap so no page can forget it, which resolves a tag to a
//! definition and registers it. It knows nothing about how the tag came
//! to be needed — a view rendering it, a shadow root announcing by
//! hand, or anything else that dispatches the event.
//!
//! Resolution is by NAME, in two hops, and both are SUBSCRIPTIONS
//! rather than one-shot reads, because each hop changes for a different
//! reason and both have to be live:
//!
//! 1. `id:<tag>`'s `db.name/referent` — the entity the tag means now.
//!    This is what fires when a tag is rendered before anything defines
//!    it: the element sits inert, and the definition arriving later
//!    registers it with nothing re-rendered.
//! 2. that entity's `method` dictionary. An edit can move either hop
//!    and the registry cannot tell which in advance: notation that
//!    names the entity supersedes method facts in place, so only this
//!    hop changes, while `tonk element add` derives a new element and
//!    repoints the name, so hop one changes and this one follows.
//!    Watching both is what carries a redefinition, a single added
//!    method, and a wholesale swap alike through to instances already
//!    on the page.
//!
//! While a page opens only the reads are made. The dictionaries are
//! watched from [`WATCH_AFTER`] on and read once more then, so a change
//! made in between shows late and is not missed.
//!
//! Each frame re-reads rather than merging the delta it was handed: a
//! subscription is used as a change notification, and the truth comes
//! from a fresh read. Method dictionaries are small, and it keeps this
//! code from having to agree with the wire's delta shape.
//!
//! A tag that resolves to nothing is left alone — the element stays
//! inert, exactly as before it announced — but its subscriptions stay
//! open, which is what makes "define it later" work.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::rc::Rc;

use futures_util::future::join_all;
use js_sys::Reflect;
use wasm_bindgen::{JsCast, JsValue, prelude::Closure};
use web_sys::{CustomEvent, Element, window};

use tonk_host::consumer::{self, Subscription};
use tonk_host::events::ELEMENT_NEEDED;

use crate::element_query::{ELEMENT_DICTIONARIES, dictionary, name_query};
use crate::element_source::{ElementDefinition, element_module};

/// The runtime asset, embedded so the guest bundle carries it and no
/// extra fetch stands between a rendered tag and its definition.
const RUNTIME: &str = include_str!("../assets/element-runtime.js");

/// How long after an element is registered its dictionaries are watched, in
/// milliseconds: past the opening of the page that needed it.
const WATCH_AFTER: i32 = 1500;

/// Everything held open for one watched tag.
struct Watch {
    /// The element the subscriptions are dispatched from. Kept in the
    /// document so `with` routing context keeps resolving.
    consumer: Element,
    /// Live subscription on `id:<tag>`'s referent.
    _name: Option<Subscription>,
    /// Live subscriptions on the current entity's dictionaries, one
    /// per entry of [`ELEMENT_DICTIONARIES`], replaced together when
    /// the name comes to mean a different entity.
    ///
    /// One each rather than one for all, because they are separate
    /// queries: binding two keyed collections in one would join entry
    /// against entry and hand back their cross product, and an element
    /// with methods but no defaults — which is most of them — would
    /// match neither.
    dictionaries: Vec<Subscription>,
    /// The entity the tag currently names, so a name frame that does
    /// not actually move it does not churn the methods subscription.
    entity: Option<String>,
    /// The last module source applied, so an unchanged frame does not
    /// re-run every instance's `connected`.
    applied: Option<String>,
    /// Whether a read of the dictionaries is under way.
    reading: bool,
    /// Whether a frame came while it was, so that what it reads may be
    /// from before the change the frame tells of.
    stale: bool,
}

thread_local! {
    /// One watch per tag. Realm-global, like `customElements` itself.
    static WATCHED: RefCell<HashMap<String, Rc<RefCell<Watch>>>> =
        RefCell::new(HashMap::new());
}

/// Install the runtime and the listener that answers it. Idempotent.
pub fn install() {
    let Some(document) = window().and_then(|w| w.document()) else {
        return;
    };
    if Reflect::get(&js_sys::global(), &"__tonkElementRegistry".into())
        .is_ok_and(|held| held.is_truthy())
    {
        return;
    }
    let _ = Reflect::set(
        &js_sys::global(),
        &"__tonkElementRegistry".into(),
        &JsValue::TRUE,
    );

    let listener = Closure::<dyn Fn(CustomEvent)>::new(|event: CustomEvent| {
        let Some(tag) = tag_of(&event) else {
            return;
        };
        // Claim it synchronously: the announcement is only remembered
        // when someone claims it, so a tag announced with no listener
        // is offered again rather than lost. Claiming means "mine to
        // answer" — the resolution below may still find nothing.
        event.prevent_default();
        let Some(source) = event
            .target()
            .and_then(|target| target.dyn_into::<Element>().ok())
        else {
            return;
        };
        wasm_bindgen_futures::spawn_local(async move {
            watch(&source, &tag).await;
        });
    });
    let _ = document
        .add_event_listener_with_callback(ELEMENT_NEEDED, listener.as_ref().unchecked_ref());
    // The listener lives as long as the document; there is nothing to
    // unregister it, so leaking the closure is the correct lifetime.
    listener.forget();

    // Injected LAST so the listener above is in place before the
    // runtime's first sweep. The runtime starts watching on its own
    // evaluation, which happens on a later task than this insertion —
    // it cannot be started from here.
    crate::element_source::execute(&document, RUNTIME);
}

/// Begin watching `tag`, if not already.
///
/// The consumer element is parked next to whatever announced the tag so
/// it shares that element's `with` ancestry, and stays in the document
/// for as long as the realm cares about the tag. A tag is watched once
/// per realm because `customElements` is realm-global: the first
/// announcement's routing context is the one that governs.
async fn watch(source: &Element, tag: &str) {
    let existing = WATCHED.with(|watched| watched.borrow().contains_key(tag));
    if existing {
        return;
    }
    let Some(document) = source.owner_document() else {
        return;
    };
    let Ok(consumer) = document.create_element("tonk-element-watch") else {
        return;
    };
    let _ = consumer.set_attribute("hidden", "");
    let _ = consumer.set_attribute("data-tag", tag);
    // Carry the announcing element's routing context onto the watch
    // explicitly. `resolve_with` reads `with` off the consumer ITSELF,
    // and the host's observer that stamps it onto descendants runs on a
    // later task — so a watch that subscribed on creation would race it
    // and resolve no context at all. Copying it is also more honest:
    // the definition is fetched from the branch the element that needed
    // it was rendering against, not from wherever the watch landed.
    if let Some(context) = source
        .closest("[with]")
        .ok()
        .flatten()
        .and_then(|ancestor| ancestor.get_attribute("with"))
        .filter(|value| !value.is_empty())
    {
        let _ = consumer.set_attribute("with", &context);
    }
    // Alongside the announcing element rather than inside it: an author
    // element's children are its own business, and a sibling shares the
    // same `with` ancestry.
    let parent = source
        .parent_element()
        .or_else(|| document.document_element());
    let Some(parent) = parent else {
        return;
    };
    if parent.append_child(&consumer).is_err() {
        return;
    }

    let watch = Rc::new(RefCell::new(Watch {
        consumer: consumer.clone(),
        _name: None,
        dictionaries: Vec::new(),
        entity: None,
        applied: None,
        reading: false,
        stale: false,
    }));
    WATCHED.with(|watched| {
        watched
            .borrow_mut()
            .insert(tag.to_owned(), Rc::clone(&watch))
    });

    install_frame_handlers(&consumer, tag);

    // Subscribe to the NAME first and keep it open even when it
    // resolves to nothing: that open subscription is what turns "this
    // tag has no definition" into "not yet".
    let Ok(body) = serde_wasm_bindgen::to_value(&name_query(tag)) else {
        return;
    };
    let subscribe = async {
        match consumer::subscribe_claimed(&consumer, &body, Some(&"name".into())).await {
            Ok(subscription) => watch.borrow_mut()._name = Some(subscription),
            Err(error) => {
                web_sys::console::warn_1(
                    &format!("<{tag}>: name subscription failed: {}", error.message).into(),
                );
            }
        }
    };

    // Resolve once now rather than waiting to be told. A host may or
    // may not open a subscription with a frame carrying current state;
    // depending on that would make first registration a race against a
    // detail of the transport. From here on the subscription carries
    // changes, which is all it is needed for.
    futures_util::join!(subscribe, refresh(tag, "name"));
}

/// Attach the `reset` / `update` / `error` methods the host calls on a
/// consumer. Every frame means the same thing here — something under
/// this tag changed — so all three route to one re-read.
fn install_frame_handlers(consumer: &Element, tag: &str) {
    for method in ["reset", "update"] {
        let tag = tag.to_owned();
        let handler = Closure::<dyn Fn(JsValue, JsValue)>::new(move |_payload, opts: JsValue| {
            let stream = Reflect::get(&opts, &"tag".into())
                .ok()
                .and_then(|value| value.as_string())
                .unwrap_or_default();
            let tag = tag.clone();
            wasm_bindgen_futures::spawn_local(async move {
                refresh(&tag, &stream).await;
            });
        });
        let _ = Reflect::set(consumer, &method.into(), handler.as_ref().unchecked_ref());
        handler.forget();
    }
    // An errored stream leaves the element as it is; logging beats
    // failing the view that rendered it.
    let tag_for_error = tag.to_owned();
    let on_error = Closure::<dyn Fn(JsValue, JsValue)>::new(move |payload: JsValue, _opts| {
        // Stringified into the message rather than passed as a second
        // argument: a bare object logs as `[object Object]` wherever the
        // console is captured as text, which is every place anyone reads
        // this from.
        let detail = js_sys::JSON::stringify(&payload)
            .ok()
            .and_then(|text| text.as_string())
            .unwrap_or_else(|| format!("{payload:?}"));
        web_sys::console::warn_1(
            &format!("<{tag_for_error}>: subscription error: {detail}").into(),
        );
    });
    let _ = Reflect::set(consumer, &"error".into(), on_error.as_ref().unchecked_ref());
    on_error.forget();
}

/// Re-read after a frame on `stream` and apply whatever is current.
async fn refresh(tag: &str, stream: &str) {
    let Some(watch) = WATCHED.with(|watched| watched.borrow().get(tag).map(Rc::clone)) else {
        return;
    };
    let consumer = watch.borrow().consumer.clone();

    if stream == "name" {
        let entity = named_entity(&consumer, tag).await;
        let unchanged = watch.borrow().entity == entity;
        if unchanged {
            return;
        }
        watch.borrow_mut().entity = entity.clone();
        // Drop the old streams before opening the new ones: the tag now
        // means something else, and frames from the old entity would
        // otherwise keep re-registering it.
        watch.borrow_mut().dictionaries.clear();
        watch.borrow_mut().applied = None;
        let Some(entity) = entity else {
            return;
        };
        // Same reason as the name hop: read now rather than waiting for
        // the subscriptions to volunteer. One re-read covers every
        // dictionary, since the module is rendered from all of them.
        Box::pin(refresh(tag, "method")).await;
        // The streams tell only of later changes, and what they open with is
        // the same again. Opened while the page is, they'd hold up its
        // views, which the same worker draws.
        crate::element::sleep(WATCH_AFTER).await;
        let current = || watch.borrow().entity.as_ref() == Some(&entity);
        if !current() {
            return;
        }
        let subscribe = ELEMENT_DICTIONARIES.iter().map(async |(field, domain)| {
            let body = dictionary_query(&entity, field, domain)?;
            match consumer::subscribe_claimed(&consumer, &body, Some(&(*field).into())).await {
                Ok(subscription) => Some(subscription),
                Err(error) => {
                    web_sys::console::warn_1(
                        &format!("<{tag}>: {field} subscription failed: {}", error.message).into(),
                    );
                    None
                }
            }
        });
        let opened = join_all(subscribe).await;
        // The name may have moved on while they were opened: these are then
        // another entity's, and end here.
        if !current() {
            return;
        }
        watch.borrow_mut().dictionaries = opened.into_iter().flatten().collect();
        // What changed before they were open, whether or not a stream opens
        // with a frame.
        Box::pin(refresh(tag, "method")).await;
        return;
    }

    // Each of an element's streams opens with a frame, and all of them say
    // the same: read again. One read after the last of them answers for all.
    if watch.borrow().reading {
        watch.borrow_mut().stale = true;
        return;
    }
    watch.borrow_mut().reading = true;
    loop {
        watch.borrow_mut().stale = false;
        apply(tag, &watch, &consumer).await;
        if !watch.borrow().stale {
            break;
        }
    }
    watch.borrow_mut().reading = false;
}

/// Read what `tag` is defined as now, and register it where that is new.
async fn apply(tag: &str, watch: &RefCell<Watch>, consumer: &Element) {
    let Some(entity) = watch.borrow().entity.clone() else {
        return;
    };
    // Any stream re-reads every dictionary: the module is rendered
    // from all of them together, and `applied` below is what keeps the
    // extra reads from costing a re-registration.
    let definition = definition_of(consumer, &entity).await;
    // The tag may have come to name another while this was read.
    if watch.borrow().entity.as_ref() != Some(&entity) {
        return;
    }
    if definition.methods.is_empty() {
        return;
    }
    let source = element_module(tag, &definition);
    let already = watch.borrow().applied.as_deref() == Some(source.as_str());
    if already {
        return;
    }
    watch.borrow_mut().applied = Some(source.clone());
    if let Some(document) = consumer.owner_document() {
        // Keyed by tag, not by content hash: a definition reverted to
        // one already seen must still take effect.
        crate::element_source::execute_keyed(&document, tag, &source);
    }
}

/// The `detail.tag` of an announcement, when it carries one.
fn tag_of(event: &CustomEvent) -> Option<String> {
    Reflect::get(&event.detail(), &"tag".into())
        .ok()?
        .as_string()
        .filter(|tag| !tag.is_empty())
}

/// Hop one: `id:<tag>` -> the entity the tag currently names.
async fn named_entity(consumer: &Element, tag: &str) -> Option<String> {
    let body = serde_wasm_bindgen::to_value(&name_query(tag)).ok()?;
    let rows = consumer::query(consumer, &body).await.ok()?;
    first_field(&rows, "entity")
}

/// The wire query for one of an entity's dictionaries, serialized for
/// the host bridge.
fn dictionary_query(entity: &str, field: &str, domain: &str) -> Option<JsValue> {
    let query = dictionary(entity, field, domain).ok()?;
    serde_wasm_bindgen::to_value(&query).ok()
}

/// Hop two: every dictionary the entity carries, each folded to
/// `(key, value)` in key order.
///
/// A dictionary an element declares none of reads empty, which is the
/// common case for all but `method` and is not an error.
async fn definition_of(consumer: &Element, entity: &str) -> ElementDefinition {
    let mut out = ElementDefinition::default();
    let read = ELEMENT_DICTIONARIES.iter().map(async |(field, domain)| {
        let body = dictionary_query(entity, field, domain)?;
        Some((field, dictionary_of(consumer, &body, field).await))
    });
    for (field, entries) in join_all(read).await.into_iter().flatten() {
        match *field {
            "method" => out.methods = entries,
            "attribute" => out.attributes = entries,
            "getter" => out.getters = entries,
            "setter" => out.setters = entries,
            // Unreachable while the list and this match agree; a new
            // dictionary added to one and not the other reads as
            // "declares none" rather than as a panic in a browser.
            _ => {}
        }
    }
    out
}

/// Run `body` and fold `field` — a keyed dictionary — out of the
/// response.
///
/// A dictionary query answers one flat row per ENTRY, each carrying a
/// one-entry `{key: value}` map under the field, so reading the first
/// row would see one entry and call it the whole map. Merge them.
async fn dictionary_of(
    consumer: &Element,
    body: &JsValue,
    field: &str,
) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    let Ok(rows) = consumer::query(consumer, body).await else {
        return out;
    };
    let Ok(rows) = rows.dyn_into::<js_sys::Array>() else {
        return out;
    };
    for row in rows.iter() {
        let Ok(fields) = Reflect::get(&row, &"fields".into()) else {
            continue;
        };
        let Ok(entries) = Reflect::get(&fields, &field.into()) else {
            continue;
        };
        if entries.is_undefined() || entries.is_null() {
            continue;
        }
        let object: js_sys::Object = entries.clone().unchecked_into();
        for key in js_sys::Object::keys(&object).iter() {
            let Some(key) = key.as_string() else { continue };
            if let Ok(value) = Reflect::get(&entries, &key.clone().into())
                && let Some(text) = value.as_string()
            {
                out.insert(key, text);
            }
        }
    }
    out
}

/// The named field of the first row of a query response.
fn first_field(rows: &JsValue, field: &str) -> Option<String> {
    let rows: js_sys::Array = rows.clone().dyn_into().ok()?;
    let row = rows.get(0);
    let fields = Reflect::get(&row, &"fields".into()).ok()?;
    Reflect::get(&fields, &field.into()).ok()?.as_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use wasm_bindgen_test::wasm_bindgen_test_configure;
    use web_sys::Document;

    wasm_bindgen_test_configure!(run_in_browser);

    /// A mutable stand-in for the branch: the name bindings, method
    /// dictionaries and attribute defaults the fake host answers from.
    /// Tests mutate it and then push a frame, which is exactly the
    /// shape of a real edit.
    #[derive(Default)]
    struct Branch {
        names: HashMap<String, String>,
        /// Entity -> field -> entries, mirroring [`ELEMENT_DICTIONARIES`]:
        /// keyed by field name so the fake host answers every dictionary
        /// the registry asks for without a table per kind. A field with
        /// no entry reads empty, which is what "declares none of these"
        /// looks like.
        dictionaries: HashMap<String, HashMap<String, BTreeMap<String, String>>>,
    }

    thread_local! {
        static BRANCH: RefCell<Branch> = RefCell::new(Branch::default());
        /// What the fake host was asked: the reads, then the subscriptions.
        static ASKED: RefCell<[Vec<String>; 2]> = const { RefCell::new([Vec::new(), Vec::new()]) };
        static HOST_INSTALLED: RefCell<bool> = const { RefCell::new(false) };
    }

    fn document() -> Document {
        window().expect("window").document().expect("document")
    }

    fn define(tag: &str, entity: &str, methods: &[(&str, &str)]) {
        define_with_defaults(tag, entity, methods, &[]);
    }

    /// [`define`] plus the element's attribute defaults.
    fn define_with_defaults(
        tag: &str,
        entity: &str,
        methods: &[(&str, &str)],
        attributes: &[(&str, &str)],
    ) {
        define_dictionaries(
            tag,
            entity,
            &[("method", methods), ("attribute", attributes)],
        );
    }

    /// [`define`] over any of the element's dictionaries, named the way
    /// [`ELEMENT_DICTIONARIES`] names them.
    fn define_dictionaries(tag: &str, entity: &str, maps: &[(&str, &[(&str, &str)])]) {
        BRANCH.with(|branch| {
            let mut branch = branch.borrow_mut();
            branch.names.insert(tag.to_owned(), entity.to_owned());
            for (field, kv) in maps {
                branch
                    .dictionaries
                    .entry((*field).to_owned())
                    .or_default()
                    .insert(
                        entity.to_owned(),
                        kv.iter()
                            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                            .collect(),
                    );
            }
        });
    }

    /// Push a frame on one stream of one tag's watch, the way the host
    /// does when the branch moves under a live subscription.
    fn notify(tag: &str, stream: &str) {
        let selector = format!("tonk-element-watch[data-tag=\"{tag}\"]");
        let Ok(Some(watch)) = document().query_selector(&selector) else {
            panic!("no watch element for <{tag}>; was it ever announced?");
        };
        let reset = Reflect::get(&watch, &"reset".into()).expect("reset present");
        let reset: js_sys::Function = reset.dyn_into().expect("reset is a function");
        let opts = js_sys::Object::new();
        let _ = Reflect::set(&opts, &"tag".into(), &stream.into());
        reset
            .call2(&watch, &JsValue::NULL, &opts)
            .expect("call reset");
    }

    /// Claim `tonk-query` and `tonk-subscribe` and answer from
    /// [`BRANCH`]. Installed once per realm.
    ///
    /// Stands down when another host already claimed the event: this
    /// listener sits on `document`, so every consumer event in the realm
    /// bubbles through it, including ones a test's own element-level
    /// stub has answered.
    fn install_fake_host() {
        if HOST_INSTALLED.with(|installed| *installed.borrow()) {
            return;
        }
        HOST_INSTALLED.with(|installed| *installed.borrow_mut() = true);

        let on_query = Closure::<dyn Fn(CustomEvent)>::new(move |event: CustomEvent| {
            if event.default_prevented() {
                return;
            }
            let detail = event.detail();
            let Ok(query) = Reflect::get(&detail, &"query".into()) else {
                return;
            };
            // Read the body back through serde, not `JSON.stringify`:
            // `serde_wasm_bindgen` renders a Rust map as a JS `Map`,
            // whose contents stringify as `{}`.
            let body = serde_wasm_bindgen::from_value::<serde_json::Value>(query)
                .map(|value| value.to_string())
                .unwrap_or_default();
            // Claim only the two shapes this branch knows. A
            // document-level listener sees every consumer query in the
            // realm — `<tonk-display>` boots and subscribes in other
            // tests of this same suite — and answering those would
            // change how they behave. Leaving them unclaimed is the
            // difference between a stand-in and a hijack.
            if !ours(&body) {
                return;
            }
            let rows = answer(&body);
            ASKED.with(|asked| asked.borrow_mut()[0].push(body));
            let promise = js_sys::Promise::resolve(&rows);
            let _ = Reflect::set(&detail, &"result".into(), &promise);
            event.prevent_default();
        });
        let _ = document().add_event_listener_with_callback(
            tonk_host::events::QUERY,
            on_query.as_ref().unchecked_ref(),
        );
        on_query.forget();

        let on_subscribe = Closure::<dyn Fn(CustomEvent)>::new(move |event: CustomEvent| {
            if event.default_prevented() {
                return;
            }
            let detail = event.detail();
            let body = Reflect::get(&detail, &"query".into())
                .ok()
                .and_then(|query| serde_wasm_bindgen::from_value::<serde_json::Value>(query).ok())
                .map(|value| value.to_string())
                .unwrap_or_default();
            if !ours(&body) {
                return;
            }
            ASKED.with(|asked| asked.borrow_mut()[1].push(body));
            // A subscription handle with a no-op cancel is all the
            // consumer contract requires; frames are pushed by `notify`.
            let subscription = js_sys::Object::new();
            let _ = Reflect::set(
                &subscription,
                &"cancel".into(),
                &js_sys::Function::new_no_args(""),
            );
            let _ = Reflect::set(&detail, &"subscription".into(), &subscription);
            event.prevent_default();
        });
        let _ = document().add_event_listener_with_callback(
            tonk_host::events::SUBSCRIBE,
            on_subscribe.as_ref().unchecked_ref(),
        );
        on_subscribe.forget();
    }

    /// Whether a query body is one of the three this fake branch
    /// serves.
    ///
    /// The attribute domain has to be listed even though most tests
    /// declare no defaults: leaving it out does not mean "answers
    /// none", it means the query is never claimed, and the registry
    /// then waits on a result nobody will produce — which showed up as
    /// every element failing to register at all.
    fn ours(body: &str) -> bool {
        body.contains("db.name/referent")
            || ELEMENT_DICTIONARIES
                .iter()
                .any(|(_, domain)| body.contains(domain))
    }

    /// The rows the fake branch returns for one query body.
    fn answer(body: &str) -> js_sys::Array {
        let rows = js_sys::Array::new();
        if body.contains("db.name/referent") {
            let entity = BRANCH.with(|branch| {
                branch
                    .borrow()
                    .names
                    .iter()
                    .find(|(tag, _)| body.contains(&format!("id:{tag}")))
                    .map(|(_, entity)| entity.clone())
            });
            if let Some(entity) = entity {
                let fields = js_sys::Object::new();
                let _ = Reflect::set(&fields, &"entity".into(), &entity.into());
                let row = js_sys::Object::new();
                let _ = Reflect::set(&row, &"fields".into(), &fields);
                rows.push(&row);
            }
            return rows;
        }
        // The LONGEST matching domain wins. The four are distinct
        // strings today, but one being a prefix of another — which a
        // rename could introduce — would otherwise have the shorter
        // arm answer for the longer one's query, and the registry
        // would read a dictionary of the wrong kind without error.
        let matched = ELEMENT_DICTIONARIES
            .iter()
            .filter(|(_, domain)| body.contains(domain))
            .max_by_key(|(_, domain)| domain.len());
        if let Some((field, _)) = matched {
            let found = BRANCH.with(|branch| {
                let branch = branch.borrow();
                branch
                    .dictionaries
                    .get(*field)?
                    .iter()
                    .find(|(entity, _)| body.contains(entity.as_str()))
                    .map(|(entity, entries)| (entity.clone(), entries.clone()))
            });
            if let Some((entity, entries)) = found {
                // One flat row per entry, as the wire delivers a keyed
                // collection. An empty map yields no rows at all, which
                // is what an element declaring no defaults looks like.
                for (key, value) in entries {
                    let map = js_sys::Object::new();
                    let _ = Reflect::set(&map, &key.into(), &value.into());
                    let fields = js_sys::Object::new();
                    let _ = Reflect::set(&fields, &(*field).into(), &map);
                    let row = js_sys::Object::new();
                    let _ = Reflect::set(&row, &"this".into(), &entity.clone().into());
                    let _ = Reflect::set(&row, &"fields".into(), &fields);
                    rows.push(&row);
                }
            }
        }
        rows
    }

    /// Give anything in flight a bounded chance to happen, for
    /// asserting that it does NOT. Polling a negative with
    /// [`settle_until`] burns its whole budget every time — cheap when
    /// a page is shared, seconds each under one process per test.
    async fn settle_briefly() {
        for _ in 0..20 {
            let promise = js_sys::Promise::new(&mut |resolve, _| {
                let _ = window()
                    .expect("window")
                    .set_timeout_with_callback_and_timeout_and_arguments_0(
                        resolve.unchecked_ref(),
                        0,
                    );
            });
            let _ = wasm_bindgen_futures::JsFuture::from(promise).await;
        }
    }

    async fn settle_until(done: impl Fn() -> bool) {
        for _ in 0..400 {
            if done() {
                return;
            }
            let promise = js_sys::Promise::new(&mut |resolve, _| {
                let _ = window()
                    .expect("window")
                    .set_timeout_with_callback_and_timeout_and_arguments_0(
                        resolve.unchecked_ref(),
                        0,
                    );
            });
            let _ = wasm_bindgen_futures::JsFuture::from(promise).await;
        }
    }

    /// Render `tag` and wait for the registry to have looked it up.
    async fn render(tag: &str) -> Element {
        install_fake_host();
        install();
        let host = document().create_element(tag).expect("create element");
        document()
            .body()
            .expect("body")
            .append_child(&host)
            .expect("attach");
        // The watch element appearing is the registry's own signal that
        // it has taken the tag on.
        let selector = format!("tonk-element-watch[data-tag=\"{tag}\"]");
        settle_until(|| {
            document()
                .query_selector(&selector)
                .ok()
                .flatten()
                .is_some()
        })
        .await;
        host
    }

    fn defined(tag: &str) -> bool {
        !window()
            .expect("window")
            .custom_elements()
            .get(tag)
            .is_undefined()
    }

    /// The happy path: a tag already defined on the branch when it
    /// renders.
    #[wasm_bindgen_test::wasm_bindgen_test]
    async fn it_registers_an_element_already_defined() {
        define(
            "probe-ready",
            "did:key:zReady",
            &[("connected", "(self) => { self.textContent = 'ready'; }")],
        );
        let host = render("probe-ready").await;
        settle_until(|| host.text_content().as_deref() == Some("ready")).await;
        assert_eq!(host.text_content().as_deref(), Some("ready"));
        assert!(defined("probe-ready"));
    }

    /// Rendered with NO definition, defined afterwards, picked up with
    /// nothing re-rendered. The element sits inert in the meantime.
    #[wasm_bindgen_test::wasm_bindgen_test]
    async fn it_picks_up_a_definition_that_arrives_later() {
        let host = render("probe-late").await;
        assert!(
            !defined("probe-late"),
            "nothing defines it yet, so it must stay inert",
        );
        assert_eq!(host.text_content().as_deref(), Some(""));

        // The definition lands on the branch, and the open NAME
        // subscription is what carries it.
        define(
            "probe-late",
            "did:key:zLate",
            &[("connected", "(self) => { self.textContent = 'arrived'; }")],
        );
        notify("probe-late", "name");

        settle_until(|| host.text_content().as_deref() == Some("arrived")).await;
        assert_eq!(
            host.text_content().as_deref(),
            Some("arrived"),
            "the element already on the page should upgrade in place",
        );
    }

    /// How often `entity` was read, and how often subscribed to.
    fn asked_of(entity: &str) -> [usize; 2] {
        ASKED.with(|asked| {
            let asked = asked.borrow();
            [0, 1].map(|kind| asked[kind].iter().filter(|b| b.contains(entity)).count())
        })
    }

    #[wasm_bindgen_test::wasm_bindgen_test]
    async fn it_reads_an_element_once_before_it_watches_it() {
        define(
            "probe-once",
            "did:key:zOnce",
            &[("connected", "(self) => { self.textContent = 'v1'; }")],
        );
        let host = render("probe-once").await;
        settle_until(|| host.text_content().as_deref() == Some("v1")).await;
        assert_eq!(asked_of("did:key:zOnce"), [ELEMENT_DICTIONARIES.len(), 0]);

        // Nothing tells of this one: no stream is open yet.
        define(
            "probe-once",
            "did:key:zOnce",
            &[("connected", "(self) => { self.textContent = 'v2'; }")],
        );
        crate::element::sleep(WATCH_AFTER).await;
        settle_until(|| host.text_content().as_deref() == Some("v2")).await;
        assert_eq!(host.text_content().as_deref(), Some("v2"));
        assert_eq!(
            asked_of("did:key:zOnce"),
            [2 * ELEMENT_DICTIONARIES.len(), ELEMENT_DICTIONARIES.len()],
        );
    }

    /// Re-authoring the tag replaces the implementation for instances
    /// already on the page — `customElements.define` is never called a
    /// second time, because the wrapper dispatches through a table.
    #[wasm_bindgen_test::wasm_bindgen_test]
    async fn it_substitutes_a_redefined_implementation() {
        define(
            "probe-swap",
            "did:key:zSwap",
            &[("connected", "(self) => { self.textContent = 'v1'; }")],
        );
        let host = render("probe-swap").await;
        settle_until(|| host.text_content().as_deref() == Some("v1")).await;
        let constructor = window()
            .expect("window")
            .custom_elements()
            .get("probe-swap");

        // Same tag, same entity (its identity derives from `name`,
        // which has not changed) — only the method facts move.
        define(
            "probe-swap",
            "did:key:zSwap",
            &[("connected", "(self) => { self.textContent = 'v2'; }")],
        );
        notify("probe-swap", "method");

        settle_until(|| host.text_content().as_deref() == Some("v2")).await;
        assert_eq!(
            host.text_content().as_deref(),
            Some("v2"),
            "the live instance should be running the new implementation",
        );
        assert_eq!(
            window()
                .expect("window")
                .custom_elements()
                .get("probe-swap"),
            constructor,
            "the tag must not have been re-registered",
        );
    }

    /// Reverting to a definition already seen must still apply —
    /// the regression the content-hash de-duplication would cause.
    #[wasm_bindgen_test::wasm_bindgen_test]
    async fn it_applies_a_definition_reverted_to_an_earlier_one() {
        define(
            "probe-revert",
            "did:key:zRevert",
            &[("connected", "(self) => { self.textContent = 'first'; }")],
        );
        let host = render("probe-revert").await;
        settle_until(|| host.text_content().as_deref() == Some("first")).await;

        define(
            "probe-revert",
            "did:key:zRevert",
            &[("connected", "(self) => { self.textContent = 'second'; }")],
        );
        notify("probe-revert", "method");
        settle_until(|| host.text_content().as_deref() == Some("second")).await;

        // Back to the exact earlier source.
        define(
            "probe-revert",
            "did:key:zRevert",
            &[("connected", "(self) => { self.textContent = 'first'; }")],
        );
        notify("probe-revert", "method");
        settle_until(|| host.text_content().as_deref() == Some("first")).await;
        assert_eq!(
            host.text_content().as_deref(),
            Some("first"),
            "a reverted definition must take effect, not be skipped as seen",
        );
    }

    /// Adding a method to an element already registered: the existing
    /// implementation gains it, on instances already mounted.
    #[wasm_bindgen_test::wasm_bindgen_test]
    async fn it_adds_a_method_to_a_registered_element() {
        define(
            "probe-grow",
            "did:key:zGrow",
            &[("connected", "(self) => { self.textContent = 'grown'; }")],
        );
        let host = render("probe-grow").await;
        settle_until(|| host.text_content().as_deref() == Some("grown")).await;
        assert!(
            Reflect::get(&host, &"bump".into())
                .expect("property lookup")
                .is_undefined(),
            "no bump method yet",
        );

        define(
            "probe-grow",
            "did:key:zGrow",
            &[
                ("connected", "(self) => { self.textContent = 'grown'; }"),
                ("bump", "(self) => 'bumped'"),
            ],
        );
        notify("probe-grow", "method");

        settle_until(|| {
            Reflect::get(&host, &"bump".into())
                .map(|value| !value.is_undefined())
                .unwrap_or(false)
        })
        .await;
        let bump = Reflect::get(&host, &"bump".into()).expect("bump present");
        let bump: js_sys::Function = bump.dyn_into().expect("bump is a function");
        assert_eq!(
            bump.call0(&host).expect("call bump").as_string().as_deref(),
            Some("bumped"),
            "the instance already on the page should have gained the method",
        );
    }

    /// Repointing the NAME at a different entity swaps the definition
    /// too — the other way a tag can come to mean something else, and
    /// the one that has to re-aim the method subscription.
    #[wasm_bindgen_test::wasm_bindgen_test]
    async fn it_follows_the_name_to_a_different_entity() {
        define(
            "probe-repoint",
            "did:key:zOld",
            &[("connected", "(self) => { self.textContent = 'old'; }")],
        );
        let host = render("probe-repoint").await;
        settle_until(|| host.text_content().as_deref() == Some("old")).await;

        // A different value entirely, with the tag now naming it.
        define(
            "probe-repoint",
            "did:key:zNew",
            &[("connected", "(self) => { self.textContent = 'new'; }")],
        );
        notify("probe-repoint", "name");

        settle_until(|| host.text_content().as_deref() == Some("new")).await;
        assert_eq!(host.text_content().as_deref(), Some("new"));

        // And the OLD entity's stream must no longer reach it: a frame
        // on the stale subscription would otherwise re-register the
        // definition the tag has moved away from.
        BRANCH.with(|branch| {
            branch
                .borrow_mut()
                .dictionaries
                .entry("method".to_owned())
                .or_default()
                .insert(
                    "did:key:zOld".to_owned(),
                    [(
                        "connected".to_owned(),
                        "(self) => { self.textContent = 'resurrected'; }".to_owned(),
                    )]
                    .into_iter()
                    .collect(),
                );
        });
        notify("probe-repoint", "method");
        settle_briefly().await;
        assert_eq!(
            host.text_content().as_deref(),
            Some("new"),
            "a superseded entity must not be able to reclaim the tag",
        );
    }

    /// Many instances of one tag: all of them upgrade, and a
    /// redefinition reaches every one.
    #[wasm_bindgen_test::wasm_bindgen_test]
    async fn it_updates_every_instance_of_a_tag() {
        define(
            "probe-many",
            "did:key:zMany",
            &[("connected", "(self) => { self.textContent = 'a'; }")],
        );
        let first = render("probe-many").await;
        let others: Vec<Element> = (0..3)
            .map(|_| {
                let el = document().create_element("probe-many").expect("create");
                document()
                    .body()
                    .expect("body")
                    .append_child(&el)
                    .expect("attach");
                el
            })
            .collect();
        settle_until(|| first.text_content().as_deref() == Some("a")).await;

        define(
            "probe-many",
            "did:key:zMany",
            &[("connected", "(self) => { self.textContent = 'b'; }")],
        );
        notify("probe-many", "method");
        settle_until(|| first.text_content().as_deref() == Some("b")).await;
        for el in std::iter::once(&first).chain(others.iter()) {
            assert_eq!(
                el.text_content().as_deref(),
                Some("b"),
                "every instance should be running the new implementation",
            );
        }
    }

    /// An instance rendered AFTER registration gets the current
    /// implementation, not the one in force when the tag was first
    /// resolved.
    #[wasm_bindgen_test::wasm_bindgen_test]
    async fn it_gives_a_later_instance_the_current_implementation() {
        define(
            "probe-fresh",
            "did:key:zFresh",
            &[("connected", "(self) => { self.textContent = 'one'; }")],
        );
        let first = render("probe-fresh").await;
        settle_until(|| first.text_content().as_deref() == Some("one")).await;

        define(
            "probe-fresh",
            "did:key:zFresh",
            &[("connected", "(self) => { self.textContent = 'two'; }")],
        );
        notify("probe-fresh", "method");
        settle_until(|| first.text_content().as_deref() == Some("two")).await;

        let later = document().create_element("probe-fresh").expect("create");
        document()
            .body()
            .expect("body")
            .append_child(&later)
            .expect("attach");
        assert_eq!(
            later.text_content().as_deref(),
            Some("two"),
            "a newly rendered instance should use the current methods",
        );
    }

    /// A frame that changes nothing must not re-run `connected` on live
    /// instances — a subscription can re-deliver, and re-running a hook
    /// that has already run is a visible side effect, not a no-op.
    #[wasm_bindgen_test::wasm_bindgen_test]
    async fn it_ignores_a_frame_that_changes_nothing() {
        define(
            "probe-idem",
            "did:key:zIdem",
            &[(
                "connected",
                "(self) => { globalThis.__idemRuns = (globalThis.__idemRuns || 0) + 1; }",
            )],
        );
        let _host = render("probe-idem").await;
        let runs = || {
            Reflect::get(&js_sys::global(), &"__idemRuns".into())
                .ok()
                .and_then(|v| v.as_f64())
                .unwrap_or(0.0)
        };
        settle_until(|| runs() >= 1.0).await;
        assert_eq!(runs(), 1.0);

        // Same methods, new frame.
        notify("probe-idem", "method");
        settle_briefly().await;
        assert_eq!(
            runs(),
            1.0,
            "an unchanged definition must not re-run the hook",
        );
    }

    /// The swap hooks fire on a real branch-driven replacement, not
    /// just when `defineTonkElement` is called by hand: the outgoing
    /// definition tears down, the incoming one takes over.
    #[wasm_bindgen_test::wasm_bindgen_test]
    async fn it_runs_the_swap_hooks_on_a_branch_edit() {
        define(
            "probe-hooks",
            "did:key:zHooks",
            &[
                (
                    "connected",
                    "(self) => { self.dataset.count = '3'; self.textContent = 'v1'; }",
                ),
                (
                    "released",
                    "(self) => { globalThis.__hookLog = (globalThis.__hookLog || []).concat('released'); \
                     self.dataset.carried = self.dataset.count; }",
                ),
            ],
        );
        let host = render("probe-hooks").await;
        settle_until(|| host.text_content().as_deref() == Some("v1")).await;

        define(
            "probe-hooks",
            "did:key:zHooks",
            &[
                ("connected", "(self) => { self.textContent = 'fresh'; }"),
                (
                    "swapped",
                    "(self) => { globalThis.__hookLog = (globalThis.__hookLog || []).concat('swapped'); \
                     self.textContent = `kept ${self.dataset.carried}`; }",
                ),
            ],
        );
        notify("probe-hooks", "method");

        settle_until(|| host.text_content().as_deref() == Some("kept 3")).await;
        assert_eq!(
            host.text_content().as_deref(),
            Some("kept 3"),
            "the incoming definition should have taken over the live instance",
        );
        let log = Reflect::get(&js_sys::global(), &"__hookLog".into())
            .ok()
            .and_then(|v| v.dyn_into::<js_sys::Array>().ok())
            .map(|a| a.iter().filter_map(|v| v.as_string()).collect::<Vec<_>>())
            .unwrap_or_default();
        assert_eq!(
            log,
            vec!["released", "swapped"],
            "the outgoing definition must tear down before the incoming takes over",
        );
    }

    /// A tag that resolves to nothing stays inert and is not
    /// registered — but it IS looked up, and its watch stays open.
    #[wasm_bindgen_test::wasm_bindgen_test]
    async fn it_leaves_an_unresolvable_tag_inert() {
        let host = render("probe-unknown").await;
        assert!(
            !defined("probe-unknown"),
            "a tag that resolves to nothing must not be registered",
        );
        assert_eq!(host.text_content().as_deref(), Some(""));
        assert!(
            document()
                .query_selector("tonk-element-watch[data-tag=\"probe-unknown\"]")
                .ok()
                .flatten()
                .is_some(),
            "the watch must stay open so a later definition can arrive",
        );
    }

    #[wasm_bindgen_test::wasm_bindgen_test]
    fn it_reads_the_tag_off_an_announcement() {
        let detail = js_sys::Object::new();
        let _ = Reflect::set(&detail, &"tag".into(), &"x-y".into());
        let init = web_sys::CustomEventInit::new();
        init.set_detail(&detail);
        let event = CustomEvent::new_with_event_init_dict(ELEMENT_NEEDED, &init).expect("event");
        assert_eq!(tag_of(&event).as_deref(), Some("x-y"));

        let bare = CustomEvent::new(ELEMENT_NEEDED).expect("event");
        assert_eq!(tag_of(&bare), None);
    }

    // ── Library elements ──────────────────────────────────────────
    //
    // The elements the libraries define replaced Rust elements that only
    // ever needed the DOM. Their JS is read off the library text here,
    // so what runs under test is what a guest runs, not a restatement.

    const CORE_LIBRARY: &str = "core-elements.clj";
    const PROFILE_LIBRARY: &str = "profile-elements.clj";
    const NOTEBOOK_LIBRARY: &str = "notebook.clj";

    /// The dictionaries the library's document `path` gives `tag`, as the
    /// registry receives them: `(dictionary, [(name, source)])`.
    async fn library_element(path: &str, tag: &str) -> Vec<(String, Vec<(String, String)>)> {
        use dialog_corpus::Value;
        use dialog_notation::{Syntax, parse_document};
        use tonk_library::{Bundled, document, include, root};

        let text = document(path).expect("a document of the library");
        // The one element's own lines: reading every script is slow.
        let own = format!("(assert (tonk:element/{tag} ");
        let lines = parse_document(text).trees;
        let lines = lines.iter().map(ToString::to_string);
        let text: Vec<String> = lines.filter(|line| line.starts_with(&own)).collect();
        let included = include(&text.join("\n"), &root(), &Bundled).await;
        let text = included.expect("what it includes").text;

        let mut out: Vec<(String, Vec<(String, String)>)> = Vec::new();
        for tree in parse_document(&text).trees {
            // `(assert (tonk:element/tag :element/method {"name" "source"}))`
            let Syntax::Application(_, assert) = &tree else {
                continue;
            };
            let Some(Syntax::Application(_, said)) = assert.items.first() else {
                continue;
            };
            let [relation, Syntax::Map(entries)] = said.items.as_slice() else {
                continue;
            };
            let relation = relation.to_string();
            let Some(name) = relation.strip_prefix(":element/") else {
                continue;
            };
            let index = out.iter().position(|(known, _)| known == name);
            let index = index.unwrap_or_else(|| {
                out.push((name.to_owned(), Vec::new()));
                out.len() - 1
            });
            for (key, value) in entries {
                let (Syntax::Constant(Value::String(key)), Syntax::Constant(Value::String(value))) =
                    (key, value)
                else {
                    panic!("{tag}: {name} is a map of texts");
                };
                out[index].1.push((key.clone(), value.clone()));
            }
        }
        assert!(!out.is_empty(), "no `{tag}` in {path}");
        out
    }

    async fn define_from_library(path: &str, tag: &str) {
        let dictionaries = library_element(path, tag).await;
        let borrowed: Vec<(&str, Vec<(&str, &str)>)> = dictionaries
            .iter()
            .map(|(name, entries)| {
                (
                    name.as_str(),
                    entries
                        .iter()
                        .map(|(key, value)| (key.as_str(), value.as_str()))
                        .collect(),
                )
            })
            .collect();
        let maps: Vec<(&str, &[(&str, &str)])> = borrowed
            .iter()
            .map(|(name, entries)| (*name, entries.as_slice()))
            .collect();
        let entity = format!("did:key:zLibrary{}", tag.replace('-', ""));
        define_dictionaries(tag, &entity, &maps);
    }

    /// `window.tonk`, the host's bridge into this realm, created if the
    /// page has none yet.
    fn host_bridge() -> js_sys::Object {
        let win = window().expect("window");
        match Reflect::get(&win, &"tonk".into())
            .ok()
            .filter(|value| value.is_object())
        {
            Some(bridge) => bridge.into(),
            None => {
                let bridge = js_sys::Object::new();
                let _ = Reflect::set(&win, &"tonk".into(), &bridge);
                bridge
            }
        }
    }

    /// A host function on the bridge that records what it is called with.
    /// The host moved the page: the context changes and the bootstrap
    /// announces it, the way a pushState navigation reaches the guest.
    fn move_context(path: &str) {
        set_context(&[("origin", "https://tonk.test"), ("path", path)]);
        let announce =
            js_sys::Function::new_no_args("window.dispatchEvent(new CustomEvent('tonk:context'));");
        let _ = announce.call0(&JsValue::NULL);
    }

    fn record_bridge_calls(name: &str) -> js_sys::Array {
        let calls = js_sys::Array::new();
        let recorded = calls.clone();
        let function = Closure::<dyn FnMut(JsValue)>::new(move |payload| {
            recorded.push(&payload);
        });
        let _ = Reflect::set(
            &host_bridge(),
            &name.into(),
            function.as_ref().unchecked_ref::<js_sys::Function>(),
        );
        function.forget();
        calls
    }

    #[wasm_bindgen_test::wasm_bindgen_test]
    async fn it_reports_space_creation_until_the_command_finishes() {
        define_from_library(PROFILE_LIBRARY, "space-create").await;
        install_fake_host();
        install();
        let fixture = js_sys::Function::new_with_args(
            "bridge",
            r#"
            const state = { claims: [], navigations: [], cancelled: 0 };
            bridge.ready = Promise.resolve();
            bridge.subscribe = query => {
                state.id = query.terms.this;
                return new ReadableStream({
                    start(controller) { state.controller = controller; },
                    cancel() { state.cancelled++; },
                });
            };
            bridge.invoke = (command, record) => {
                state.claims.push({ command, record });
                return Promise.resolve({});
            };
            bridge.navigate = href => state.navigations.push(href);
            state.finish = (status, detail) => state.controller.enqueue([
                { this: state.id, fields: { status, detail } }
            ]);
            return state;
        "#,
        )
        .call1(&JsValue::NULL, &host_bridge())
        .unwrap();
        let host = document().create_element("space-create").unwrap();
        // What its dialog in the phone bar holds, as far as it reads it.
        let markup = r#"<form data-space-create-form>
            <input name="name" type="text" required>
            <textarea name="description"></textarea>
            <input type="hidden" name="open" value="true">
            <p data-space-create-error role="alert"></p>
            <button type="submit" data-space-create-submit>create space</button>
            </form>"#;
        host.set_inner_html(markup);
        host.query_selector("input[name=name]")
            .unwrap()
            .unwrap()
            .set_attribute("value", "  Test space  ")
            .unwrap();
        host.query_selector("textarea[name=description]")
            .unwrap()
            .unwrap()
            .set_text_content(Some("  A test description  "));
        document().body().unwrap().append_child(&host).unwrap();
        settle_until(|| {
            Reflect::get(&host, &"validate".into()).is_ok_and(|value| value.is_function())
        })
        .await;
        assert!(defined("space-create"), "the library control must upgrade");
        assert!(host.query_selector("button[disabled]").unwrap().is_none());
        let form = host
            .query_selector("form[data-space-create-form]")
            .unwrap()
            .unwrap();
        fire(form.unchecked_ref(), "submit");
        assert!(host.has_attribute("busy"));
        assert!(
            host.query_selector("[data-space-create-submit][disabled]")
                .unwrap()
                .is_some()
        );
        fire(form.unchecked_ref(), "submit");
        let claims: js_sys::Array = Reflect::get(&fixture, &"claims".into())
            .unwrap()
            .dyn_into()
            .unwrap();
        settle_until(|| claims.length() == 1).await;
        assert_eq!(
            claims.length(),
            1,
            "repeat submits cannot mint another space"
        );
        assert!(
            host.has_attribute("busy"),
            "accepting the transaction is not completing creation"
        );
        let claim: serde_json::Value = serde_json::from_str(
            &js_sys::JSON::stringify(&claims.get(0))
                .unwrap()
                .as_string()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(claim["command"], ":space/create");
        let record = &claim["record"];
        assert_eq!(record["name"], "Test space");
        assert_eq!(record["description"], "A test description");
        assert_eq!(record["open"], "true");
        let finish: js_sys::Function = Reflect::get(&fixture, &"finish".into())
            .unwrap()
            .dyn_into()
            .unwrap();
        finish
            .call2(
                &fixture,
                &"failed".into(),
                &"Creation failed; try again.".into(),
            )
            .unwrap();
        settle_until(|| !host.has_attribute("busy")).await;
        assert!(!host.has_attribute("busy"));
        assert_eq!(
            text_of(&host, "[data-space-create-error]"),
            "Creation failed; try again."
        );
        assert!(host.query_selector("button[disabled]").unwrap().is_none());
        let first_id = Reflect::get(&fixture, &"id".into()).unwrap();
        fire(form.unchecked_ref(), "submit");
        settle_until(|| claims.length() == 2).await;
        assert_eq!(claims.length(), 2);
        assert_ne!(Reflect::get(&fixture, &"id".into()).unwrap(), first_id);
        finish
            .call2(&fixture, &"created".into(), &"/space/did:key:zNew".into())
            .unwrap();
        let navigations: js_sys::Array = Reflect::get(&fixture, &"navigations".into())
            .unwrap()
            .dyn_into()
            .unwrap();
        settle_until(|| navigations.length() == 1 && !host.has_attribute("busy")).await;
        assert!(!host.has_attribute("busy"));
        assert!(host.query_selector("button[disabled]").unwrap().is_none());
        assert_eq!(navigations.length(), 1);
        assert_eq!(
            navigations.get(0).as_string().as_deref(),
            Some("/space/did:key:zNew")
        );
        assert_eq!(
            Reflect::get(&fixture, &"cancelled".into())
                .unwrap()
                .as_f64(),
            Some(2.0)
        );
        host.remove();

        let rejected: Element = host.clone_node_with_deep(true).unwrap().dyn_into().unwrap();
        let reject = js_sys::Function::new_no_args("return Promise.reject(new Error('offline'));");
        Reflect::set(&host_bridge(), &"invoke".into(), &reject).unwrap();
        document().body().unwrap().append_child(&rejected).unwrap();
        let form = rejected.query_selector("form").unwrap().unwrap();
        fire(form.unchecked_ref(), "submit");
        settle_until(|| {
            text_of(&rejected, "[data-space-create-error]").contains("Couldn't confirm")
        })
        .await;
        assert!(text_of(&rejected, "[data-space-create-error]").contains("Couldn't confirm"));
        assert!(
            rejected
                .query_selector("button[disabled]")
                .unwrap()
                .is_none()
        );
        assert_eq!(
            Reflect::get(&fixture, &"cancelled".into())
                .unwrap()
                .as_f64(),
            Some(3.0)
        );
        rejected.remove();
    }

    fn keydown(host: &Element, key: &str) {
        let make = js_sys::Function::new_with_args(
            "key",
            "return new KeyboardEvent('keydown', { key, bubbles: true, cancelable: true });",
        );
        let event = make
            .call1(&JsValue::NULL, &key.into())
            .expect("keyboard event");
        host.dispatch_event(event.unchecked_ref())
            .expect("dispatch");
    }

    /// A bubbling event, as the events a page raises are.
    fn fire(target: &web_sys::EventTarget, name: &str) {
        let make = js_sys::Function::new_with_args(
            "name",
            "return new Event(name, { bubbles: true, cancelable: true });",
        );
        let event = make.call1(&JsValue::NULL, &name.into()).expect("event");
        target
            .dispatch_event(event.unchecked_ref())
            .expect("dispatch");
    }

    #[wasm_bindgen_test::wasm_bindgen_test]
    async fn it_names_the_tab_through_the_host_from_the_library() {
        let titles = record_bridge_calls("setTitle");
        define_from_library(CORE_LIBRARY, "tab-title").await;
        let host = render("tab-title").await;
        settle_until(|| defined("tab-title")).await;
        assert!(
            defined("tab-title"),
            "the library definition of <tab-title> was never installed"
        );

        let _ = host.set_attribute("text", "welcome");
        settle_until(|| titles.length() >= 1).await;
        assert_eq!(
            titles.get(0).as_string().as_deref(),
            Some("welcome"),
            "a text is pushed to the host, which owns the title",
        );

        let _ = host.set_attribute("hidden", "");
        let _ = host.set_attribute("text", "unseen");
        settle_briefly().await;
        assert_eq!(titles.length(), 1, "nothing is pushed while hidden");

        let _ = host.remove_attribute("hidden");
        settle_until(|| titles.length() >= 2).await;
        assert_eq!(
            titles.get(1).as_string().as_deref(),
            Some("unseen"),
            "unhiding pushes the title it was keeping",
        );
        let _ = host.set_attribute("text", "");
        settle_briefly().await;
        assert_eq!(titles.length(), 2, "an empty text is not a title");
    }

    #[wasm_bindgen_test::wasm_bindgen_test]
    async fn it_mounts_the_location_once_the_display_is_bound() {
        define_from_library(CORE_LIBRARY, "page-mount").await;
        install_fake_host();
        install();
        let display = document().create_element("tonk-display").expect("display");
        let page = document().create_element("page-mount").expect("page");
        display.append_child(&page).expect("nest");
        let mounts = js_sys::Array::new();
        let recorded = mounts.clone();
        let on_mount = Closure::<dyn FnMut(CustomEvent)>::new(move |event: CustomEvent| {
            recorded.push(&event.detail());
        });
        let _ =
            display.add_event_listener_with_callback("mount", on_mount.as_ref().unchecked_ref());
        on_mount.forget();
        document()
            .body()
            .expect("body")
            .append_child(&display)
            .expect("attach");
        settle_until(|| defined("page-mount")).await;
        assert!(
            defined("page-mount"),
            "the library definition of <page-mount> was never installed"
        );
        settle_briefly().await;
        assert_eq!(
            mounts.length(),
            0,
            "no mount before the enclosing display is bound"
        );

        let _ = display.set_attribute("data-bound", "");
        settle_until(|| mounts.length() >= 1).await;
        let detail = mounts.get(0);
        let pathname = Reflect::get(&detail, &"pathname".into())
            .ok()
            .and_then(|value| value.as_string());
        assert!(
            pathname
                .as_deref()
                .is_some_and(|path| path.starts_with('/')),
            "the detail is the parsed location, got {pathname:?}",
        );
        assert!(
            Reflect::get(&detail, &"searchParams".into()).is_ok_and(|value| value.is_object()),
            "search params ride as a plain object",
        );

        fire(&page, "tonk:join-retry");
        settle_until(|| mounts.length() >= 2).await;
        assert_eq!(mounts.length(), 2, "a join retry mounts again");
    }

    #[wasm_bindgen_test::wasm_bindgen_test]
    async fn it_commits_on_enter_and_restores_on_escape_from_the_library() {
        define_from_library(CORE_LIBRARY, "inline-editable").await;
        let host = render("inline-editable").await;
        settle_until(|| host.get_attribute("role").as_deref() == Some("textbox")).await;
        assert!(
            defined("inline-editable"),
            "the library definition of <inline-editable> was never installed"
        );
        assert_eq!(
            host.get_attribute("role").as_deref(),
            Some("textbox"),
            "connected ran"
        );
        host.set_text_content(Some("before"));
        let changes = js_sys::Array::new();
        let recorded = changes.clone();
        let on_change = Closure::<dyn FnMut(web_sys::Event)>::new(move |_| {
            recorded.push(&JsValue::TRUE);
        });
        let _ = host.add_event_listener_with_callback("change", on_change.as_ref().unchecked_ref());
        on_change.forget();

        fire(&host, "dblclick");
        settle_briefly().await;
        assert_eq!(
            host.get_attribute("contenteditable").as_deref(),
            Some("plaintext-only"),
            "a double-click opens the edit",
        );
        host.set_text_content(Some("after"));
        keydown(&host, "Enter");
        settle_briefly().await;
        assert_eq!(
            host.get_attribute("contenteditable").as_deref(),
            Some("false"),
            "Enter ends the edit",
        );
        assert_eq!(changes.length(), 1, "a changed text fires change on commit");

        fire(&host, "dblclick");
        settle_briefly().await;
        host.set_text_content(Some("half-typed"));
        keydown(&host, "Escape");
        settle_briefly().await;
        assert_eq!(
            host.text_content().as_deref(),
            Some("after"),
            "Escape restores the text the edit began with",
        );
        assert_eq!(changes.length(), 1, "a cancelled edit fires no change");

        assert_eq!(
            Reflect::get(&host, &"value".into())
                .ok()
                .and_then(|value| value.as_string())
                .as_deref(),
            Some("after"),
            "value reads the text",
        );
        let _ = Reflect::set(&host, &"value".into(), &"set".into());
        assert_eq!(
            host.text_content().as_deref(),
            Some("set"),
            "setting value writes the text",
        );
    }

    #[wasm_bindgen_test::wasm_bindgen_test]
    async fn it_asks_the_host_to_open_recovery_on_click_from_the_library() {
        let calls = record_bridge_calls("register");
        define_from_library(PROFILE_LIBRARY, "space-login").await;
        let host = render("space-login").await;
        settle_until(|| defined("space-login")).await;
        assert!(
            defined("space-login"),
            "the library definition of <space-login> was never installed"
        );
        settle_briefly().await;

        fire(&host, "click");
        settle_until(|| calls.length() >= 1).await;
        assert_eq!(
            calls.get(0).as_string().as_deref(),
            Some(r#"{"reason":"space-login"}"#),
            "a click asks the host to open account recovery",
        );
    }

    fn space_remove_host(attributes: &[(&str, &str)]) -> Element {
        install_fake_host();
        install();
        let host = document().create_element("space-remove").expect("host");
        for (name, value) in attributes {
            let _ = host.set_attribute(name, value);
        }
        host.set_inner_html(
            r#"<button type="button" data-space-remove-open disabled>checking…</button><fake-dialog role="group" data-space-remove-dialog aria-label="confirm"><form id="remove-x" data-remove></form><button type="submit" data-space-remove-submit></button></fake-dialog>"#,
        );
        document()
            .body()
            .expect("body")
            .append_child(&host)
            .expect("attach");
        host
    }

    fn text_of(host: &Element, selector: &str) -> String {
        host.query_selector(selector)
            .ok()
            .flatten()
            .and_then(|element| element.text_content())
            .unwrap_or_default()
    }

    #[wasm_bindgen_test::wasm_bindgen_test]
    async fn it_names_delete_or_leave_for_a_hub_row_from_the_library() {
        define_from_library(PROFILE_LIBRARY, "space-remove").await;

        let local = space_remove_host(&[("data-space-name", "notes"), ("data-space-founded", "1")]);
        settle_until(|| local.get_attribute("data-space-action").is_some()).await;
        assert_eq!(
            local.get_attribute("data-space-action").as_deref(),
            Some("delete-local"),
            "a space founded here with no provider is deleted locally",
        );
        assert_eq!(text_of(&local, "[data-space-remove-open]"), "delete space");
        assert!(
            local
                .query_selector("[data-space-remove-open][disabled]")
                .ok()
                .flatten()
                .is_none(),
            "classifying enables the opener",
        );

        let invited = space_remove_host(&[
            ("data-space-name", "forum"),
            ("data-space-provider", "did:key:zHost"),
        ]);
        settle_until(|| invited.get_attribute("data-space-action").is_some()).await;
        assert_eq!(
            invited.get_attribute("data-space-action").as_deref(),
            Some("leave"),
            "a space another account provides is left",
        );
        assert_eq!(text_of(&invited, "[data-space-remove-open]"), "leave space");

        let hosted = space_remove_host(&[
            ("data-space-name", "mine"),
            ("data-space-provider", "did:key:zMe"),
            ("data-space-owner", "did:key:zMe"),
        ]);
        settle_until(|| hosted.get_attribute("data-space-action").is_some()).await;
        assert_eq!(
            hosted.get_attribute("data-space-action").as_deref(),
            Some("delete-hosted"),
            "a space this account provides is deleted, hosted copy included",
        );

        let _ = invited.set_attribute("data-space-owner", "did:key:zHost");
        settle_until(|| {
            invited.get_attribute("data-space-action").as_deref() == Some("delete-hosted")
        })
        .await;
        assert_eq!(
            invited.get_attribute("data-space-action").as_deref(),
            Some("delete-hosted"),
            "ownership arriving later re-classifies the row",
        );
    }

    #[wasm_bindgen_test::wasm_bindgen_test]
    async fn it_prepares_and_opens_the_row_dialog_from_the_library() {
        define_from_library(PROFILE_LIBRARY, "space-remove").await;
        let host = space_remove_host(&[("data-space-name", "forum")]);
        settle_until(|| host.get_attribute("data-space-action").is_some()).await;
        let dialog = host
            .query_selector("[data-space-remove-dialog]")
            .ok()
            .flatten()
            .expect("dialog");
        let shown = js_sys::Array::new();
        let recorded = shown.clone();
        let show = Closure::<dyn FnMut()>::new(move || {
            recorded.push(&JsValue::TRUE);
        });
        let _ = Reflect::set(
            &dialog,
            &"show".into(),
            show.as_ref().unchecked_ref::<js_sys::Function>(),
        );
        show.forget();

        let opener = host
            .query_selector("[data-space-remove-open]")
            .ok()
            .flatten()
            .expect("opener");
        let click = js_sys::Function::new_no_args("return new Event('click', { bubbles: true });")
            .call0(&JsValue::NULL)
            .expect("click");
        opener
            .dispatch_event(click.unchecked_ref())
            .expect("dispatch");
        settle_until(|| shown.length() >= 1).await;

        assert_eq!(shown.length(), 1, "the opener shows the row's dialog");
        assert_eq!(
            dialog.get_attribute("aria-label").as_deref(),
            Some("confirm leaving space"),
            "the dialog is prepared for the row's verb",
        );
        assert!(
            text_of(&host, "form[data-remove]").starts_with("Leave forum?"),
            "the copy names the space",
        );
        assert_eq!(text_of(&host, "[data-space-remove-submit]"), "leave space");
    }

    #[wasm_bindgen_test::wasm_bindgen_test]
    async fn it_reports_space_removal_and_allows_retry_after_failure() {
        define_from_library(PROFILE_LIBRARY, "space-remove").await;
        let host = space_remove_host(&[("data-space-name", "forum")]);
        host.insert_adjacent_html("beforeend", "<p data-space-remove-error role=alert></p>")
            .unwrap();
        settle_until(|| host.get_attribute("data-space-action").is_some()).await;
        let fixture = js_sys::Function::new_with_args(
            "bridge",
            r#"
            const state = { claims: [], cancelled: 0 };
            bridge.ready = Promise.resolve();
            bridge.subscribe = query => {
                state.id = query.terms.this;
                return new ReadableStream({
                    start(controller) { state.controller = controller; },
                    cancel() { state.cancelled++; },
                });
            };
            bridge.invoke = (command, record) => {
                state.claims.push({ command, record });
                return Promise.resolve({});
            };
            state.finish = (status, detail) => state.controller.enqueue([
                { this: state.id, fields: { status, detail } }
            ]);
            return state;
        "#,
        )
        .call1(&JsValue::NULL, &host_bridge())
        .unwrap();
        let form = host.query_selector("form[data-remove]").unwrap().unwrap();
        form.set_attribute("data-remove", "did:key:zSpace").unwrap();
        fire(form.unchecked_ref(), "submit");
        assert!(host.has_attribute("busy"));
        assert_eq!(form.get_attribute("aria-busy").as_deref(), Some("true"));
        assert_eq!(text_of(&host, "[data-space-remove-submit]"), "leaving");
        assert!(
            host.query_selector("[data-space-remove-submit][disabled]")
                .unwrap()
                .is_some()
        );
        fire(form.unchecked_ref(), "submit");
        let claims: js_sys::Array = Reflect::get(&fixture, &"claims".into())
            .unwrap()
            .dyn_into()
            .unwrap();
        settle_until(|| claims.length() == 1).await;
        assert!(
            host.has_attribute("busy"),
            "transaction acceptance is not removal completion"
        );
        assert_eq!(claims.length(), 1, "repeat submits cannot remove twice");
        let finish: js_sys::Function = Reflect::get(&fixture, &"finish".into())
            .unwrap()
            .dyn_into()
            .unwrap();
        finish
            .call2(
                &fixture,
                &"failed".into(),
                &"Removal failed; try again.".into(),
            )
            .unwrap();
        settle_until(|| !host.has_attribute("busy")).await;
        assert_eq!(
            text_of(&host, "[data-space-remove-error]"),
            "Removal failed; try again."
        );
        assert_eq!(text_of(&host, "[data-space-remove-submit]"), "leave space");
        assert!(!form.has_attribute("aria-busy"));
        assert!(
            host.query_selector("[data-space-remove-submit][disabled]")
                .unwrap()
                .is_none()
        );
        host.set_attribute("data-space-founded", "1").unwrap();
        fire(form.unchecked_ref(), "submit");
        assert_eq!(text_of(&host, "[data-space-remove-submit]"), "deleting");
        settle_until(|| claims.length() == 2).await;
        finish
            .call2(&fixture, &"removed".into(), &"".into())
            .unwrap();
        settle_until(|| !host.has_attribute("busy")).await;
        assert_eq!(text_of(&host, "[data-space-remove-error]"), "");
        assert_eq!(text_of(&host, "[data-space-remove-submit]"), "delete space");
    }

    fn drag_frame() -> Element {
        install_fake_host();
        install();
        let host = document().create_element("drag-frame").expect("frame");
        let _ = host.set_attribute(
            "style",
            "position:fixed;width:40px;height:40px;left:200px;top:150px;",
        );
        document()
            .body()
            .expect("body")
            .append_child(&host)
            .expect("attach");
        host
    }

    /// A synthetic pointer event, dispatched on `target`.
    fn pointer(target: &web_sys::EventTarget, kind: &str, x: f64, y: f64, buttons: i32) {
        let make = js_sys::Function::new_with_args(
            "kind, x, y, buttons",
            "return new PointerEvent(kind, { clientX: x, clientY: y, buttons, button: 0, pointerId: 1, pointerType: 'mouse', bubbles: true, cancelable: true });",
        );
        let event = make
            .call4(
                &JsValue::NULL,
                &kind.into(),
                &x.into(),
                &y.into(),
                &buttons.into(),
            )
            .expect("pointer event");
        target
            .dispatch_event(event.unchecked_ref())
            .expect("dispatch");
    }

    fn px(host: &Element, property: &str) -> f64 {
        let style: web_sys::CssStyleDeclaration =
            host.unchecked_ref::<web_sys::HtmlElement>().style();
        style
            .get_property_value(property)
            .ok()
            .and_then(|value| value.trim_end_matches("px").parse().ok())
            .unwrap_or(f64::NAN)
    }

    fn viewport() -> (f64, f64) {
        let win = window().expect("window");
        let read =
            |value: Result<JsValue, JsValue>| value.ok().and_then(|v| v.as_f64()).unwrap_or(0.0);
        (read(win.inner_width()), read(win.inner_height()))
    }

    #[wasm_bindgen_test::wasm_bindgen_test]
    async fn it_drags_a_frame_and_docks_it_to_the_nearest_edge_from_the_library() {
        define_from_library(CORE_LIBRARY, "drag-frame").await;
        let host = drag_frame();
        settle_until(|| host.has_attribute("inset")).await;
        let ends = js_sys::Array::new();
        let recorded = ends.clone();
        let on_end = Closure::<dyn FnMut(CustomEvent)>::new(move |event: CustomEvent| {
            recorded.push(&event.detail());
        });
        let _ = host.add_event_listener_with_callback("drag-end", on_end.as_ref().unchecked_ref());
        on_end.forget();
        let win = window().expect("window");
        let (_, vh) = viewport();
        let target_y = (vh / 2.0).floor();

        let clicks = js_sys::Array::new();
        let recorded = clicks.clone();
        let on_click = Closure::<dyn FnMut(web_sys::Event)>::new(move |_| {
            recorded.push(&JsValue::TRUE);
        });
        let _ =
            document().add_event_listener_with_callback("click", on_click.as_ref().unchecked_ref());
        on_click.forget();
        pointer(&host, "pointerdown", 220.0, 170.0, 1);
        pointer(&win, "pointermove", 80.0, target_y, 1);
        assert!(
            host.has_attribute("dragging"),
            "past the dead zone the press is a drag"
        );
        pointer(&win, "pointerup", 80.0, target_y, 0);
        // The click a browser raises right after the release is not a click.
        fire(&host, "click");
        assert_eq!(
            clicks.length(),
            0,
            "the click that ends a drag is swallowed"
        );
        settle_until(|| ends.length() >= 1).await;
        fire(&host, "click");
        assert_eq!(clicks.length(), 1, "a later click reaches the page again");

        assert!(!host.has_attribute("dragging"));
        assert_eq!(
            host.get_attribute("docked").as_deref(),
            Some("left"),
            "release docks to the nearest edge"
        );
        assert_eq!(px(&host, "left"), 16.0, "the docked edge sits at the inset");
        let expected_top = 150.0 + (target_y - 170.0);
        assert!(
            (px(&host, "top") - expected_top).abs() < 1.0,
            "docking keeps the coordinate along the edge, got {} for {expected_top}",
            px(&host, "top"),
        );
        let edge = Reflect::get(&ends.get(0), &"edge".into())
            .ok()
            .and_then(|value| value.as_string());
        assert_eq!(edge.as_deref(), Some("left"), "drag-end names the edge");
    }

    #[wasm_bindgen_test::wasm_bindgen_test]
    async fn it_treats_a_press_within_the_dead_zone_as_a_tap_from_the_library() {
        define_from_library(CORE_LIBRARY, "drag-frame").await;
        let host = drag_frame();
        settle_until(|| host.has_attribute("inset")).await;
        let clicks = js_sys::Array::new();
        let recorded = clicks.clone();
        let on_click = Closure::<dyn FnMut(web_sys::Event)>::new(move |_| {
            recorded.push(&JsValue::TRUE);
        });
        let _ =
            document().add_event_listener_with_callback("click", on_click.as_ref().unchecked_ref());
        on_click.forget();
        let win = window().expect("window");

        pointer(&host, "pointerdown", 220.0, 170.0, 1);
        pointer(&win, "pointermove", 222.0, 171.0, 1);
        assert!(!host.has_attribute("dragging"), "two pixels is still a tap");
        pointer(&win, "pointerup", 222.0, 171.0, 0);
        settle_briefly().await;

        assert_eq!(
            px(&host, "left"),
            200.0,
            "a tap leaves the frame where it was"
        );
        assert!(!host.has_attribute("docked"), "a tap does not dock");
        fire(&host, "click");
        settle_briefly().await;
        assert_eq!(
            clicks.length(),
            1,
            "the tap's click reaches the content and the page"
        );
    }

    #[wasm_bindgen_test::wasm_bindgen_test]
    async fn it_keeps_the_frame_inside_the_viewport_on_resize_from_the_library() {
        define_from_library(CORE_LIBRARY, "drag-frame").await;
        let host = drag_frame();
        settle_until(|| host.has_attribute("inset")).await;
        let (vw, _) = viewport();
        let style: web_sys::CssStyleDeclaration =
            host.unchecked_ref::<web_sys::HtmlElement>().style();
        let _ = style.set_property("left", "5000px");

        fire(&window().expect("window"), "resize");
        settle_briefly().await;

        assert_eq!(host.get_attribute("docked").as_deref(), Some("right"));
        assert_eq!(
            px(&host, "left"),
            vw - 40.0 - 16.0,
            "the frame is pulled back to the right edge"
        );
    }

    /// An account page opened by a browser with no account raises the
    /// ceremony itself once the registration resolves empty: the bar's
    /// cells are links, so that page is the door.
    #[dialog_common::test]
    async fn it_raises_the_ceremony_on_an_unlinked_account_page() {
        install_fake_host();
        install();
        let calls = record_bridge_calls("register");
        set_context(&[("origin", "https://tonk.test"), ("path", "/account")]);
        // The bar beside the panel carries the link display the door reads.
        let bar = document().create_element("nav").expect("bar");
        bar.set_class_name("hub-top");
        bar.set_inner_html(
            r#"<a data-account-trigger><span data-account-link data-state="loading"></span></a>"#,
        );
        document()
            .body()
            .expect("body")
            .append_child(&bar)
            .expect("attach");
        let host = account_settings(r#"<div class="pane" data-pane="account"></div>"#).await;
        settle_briefly().await;
        let before = calls.length();
        let registration = bar
            .query_selector("[data-account-link]")
            .expect("query")
            .expect("the link display");
        let _ = registration.set_attribute("data-state", "empty");
        settle_until(|| calls.length() > before).await;
        let asked: serde_json::Value =
            serde_json::from_str(&calls.get(before).as_string().expect("a payload")).expect("json");
        assert_eq!(asked["reason"], "needs-account");
        assert_eq!(host.get_attribute("data-linking").as_deref(), Some("true"));
        // The fake host is shared by every test on this page; leave it
        // on the spaces path the others expect.
        set_context(&[("origin", "https://tonk.test"), ("path", "/")]);
        host.remove();
        bar.remove();
    }

    /// Option on "add an account" asks which Tonk to sign in through: the
    /// account page reached with a bare `?via` raises that ceremony rather
    /// than the email one.
    #[dialog_common::test]
    async fn it_asks_which_tonk_on_an_account_page_reached_with_option() {
        install_fake_host();
        install();
        let calls = record_bridge_calls("register");
        set_context(&[
            ("origin", "https://tonk.test"),
            ("path", "/account"),
            ("search", "?via"),
        ]);
        let bar = document().create_element("nav").expect("bar");
        bar.set_class_name("hub-top");
        bar.set_inner_html(
            r#"<a data-account-trigger><span data-account-link data-state="loading"></span></a>"#,
        );
        document()
            .body()
            .expect("body")
            .append_child(&bar)
            .expect("attach");
        let host = account_settings(r#"<div class="pane" data-pane="account"></div>"#).await;
        settle_briefly().await;
        let before = calls.length();
        let registration = bar
            .query_selector("[data-account-link]")
            .expect("query")
            .expect("the link display");
        let _ = registration.set_attribute("data-state", "empty");
        settle_until(|| calls.length() > before).await;
        let asked: serde_json::Value =
            serde_json::from_str(&calls.get(before).as_string().expect("a payload")).expect("json");
        assert_eq!(asked["reason"], "sign-in-via");
        // Close the ceremony the way the top page does, and let the panel
        // settle, so nothing it raised is still up to be suspended into
        // whichever test records next.
        let closed = js_sys::Function::new_no_args(
            "window.dispatchEvent(new CustomEvent('tonk:registration-closed'));",
        );
        let _ = closed.call0(&JsValue::NULL);
        settle_until(|| host.get_attribute("data-linking").as_deref() != Some("true")).await;
        settle_briefly().await;
        host.remove();
        bar.remove();
        set_context(&[
            ("origin", "https://tonk.test"),
            ("path", "/"),
            ("search", ""),
        ]);
    }

    /// The account page asks for the face each visit wants, even with a
    /// ceremony already up. Option after a plain click, whose ceremony a
    /// route change left suspended, asks for the face that names a Tonk
    /// instead of bringing the email back; a plain visit after Option asks
    /// for the email again.
    #[dialog_common::test]
    async fn it_asks_for_the_face_each_visit_wants_with_a_ceremony_up() {
        install_fake_host();
        install();
        let calls = record_bridge_calls("register");
        let visit = |path: &str, search: &str| {
            set_context(&[
                ("origin", "https://tonk.test"),
                ("path", path),
                ("search", search),
            ]);
            let moved = js_sys::Function::new_no_args(
                "window.dispatchEvent(new CustomEvent('tonk:context'));",
            );
            let _ = moved.call0(&JsValue::NULL);
        };
        let reasons_since = |from: u32| -> Vec<String> {
            (from..calls.length())
                .filter_map(|at| calls.get(at).as_string())
                .filter_map(|payload| serde_json::from_str::<serde_json::Value>(&payload).ok())
                .filter_map(|asked| asked["reason"].as_str().map(str::to_owned))
                .collect()
        };
        set_context(&[
            ("origin", "https://tonk.test"),
            ("path", "/account"),
            ("search", ""),
        ]);
        let bar = document().create_element("nav").expect("bar");
        bar.set_class_name("hub-top");
        bar.set_inner_html(
            r#"<a data-account-trigger><span data-account-link data-state="loading"></span></a>"#,
        );
        document()
            .body()
            .expect("body")
            .append_child(&bar)
            .expect("attach");
        let host = account_settings(r#"<div class="pane" data-pane="account"></div>"#).await;
        settle_briefly().await;
        let registration = bar
            .query_selector("[data-account-link]")
            .expect("query")
            .expect("the link display");
        let plain = calls.length();
        let _ = registration.set_attribute("data-state", "empty");
        settle_until(|| {
            reasons_since(plain)
                .iter()
                .any(|reason| reason == "needs-account")
        })
        .await;

        visit("/", "");
        settle_briefly().await;
        let option = calls.length();
        visit("/account", "?via");
        settle_until(|| {
            reasons_since(option)
                .iter()
                .any(|reason| reason == "sign-in-via")
        })
        .await;

        let again = calls.length();
        visit("/account", "");
        settle_until(|| {
            reasons_since(again)
                .iter()
                .any(|reason| reason == "needs-account")
        })
        .await;

        let closed = js_sys::Function::new_no_args(
            "window.dispatchEvent(new CustomEvent('tonk:registration-closed'));",
        );
        let _ = closed.call0(&JsValue::NULL);
        settle_until(|| host.get_attribute("data-linking").as_deref() != Some("true")).await;
        settle_briefly().await;
        host.remove();
        bar.remove();
        set_context(&[
            ("origin", "https://tonk.test"),
            ("path", "/"),
            ("search", ""),
        ]);
    }

    /// Option on "add an account" points the link at the ask for another
    /// Tonk for that one click: the guest's relay, which reads the link at
    /// the document, sees `/account?via`, and the link is put back after.
    /// Without Option, or on a cell that is not offering to add an account,
    /// the relay reads the link as it is.
    #[dialog_common::test]
    async fn it_points_the_account_link_at_another_tonk_while_option_is_held() {
        install_fake_host();
        install();
        define_from_library(PROFILE_LIBRARY, "hub-bar").await;
        let bar = document().create_element("hub-bar").expect("bar");
        bar.set_inner_html(
            r#"<nav><a data-account-trigger href="/account">add an account</a></nav>"#,
        );
        document()
            .body()
            .expect("body")
            .append_child(&bar)
            .expect("attach");
        settle_until(|| defined("hub-bar")).await;
        settle_briefly().await;
        let trigger = bar
            .query_selector("[data-account-trigger]")
            .expect("query")
            .expect("the account cell");
        // Stands in for the guest's relay: it takes every link click at
        // the document, capturing, and follows the link as it reads then.
        let relay = js_sys::Function::new_with_args(
            "add",
            "if (add) {
               globalThis.__tonkRelayed = [];
               globalThis.__tonkRelay = (event) => {
                 event.preventDefault();
                 globalThis.__tonkRelayed.push(event.target.closest('a')?.getAttribute('href'));
               };
               document.addEventListener('click', globalThis.__tonkRelay, true);
             } else {
               document.removeEventListener('click', globalThis.__tonkRelay, true);
             }
             return globalThis.__tonkRelayed;",
        );
        let relayed: js_sys::Array = relay
            .call1(&JsValue::NULL, &JsValue::TRUE)
            .expect("the relay")
            .unchecked_into();
        let click = js_sys::Function::new_with_args(
            "target, alt",
            "target.dispatchEvent(new MouseEvent('click', { bubbles: true, cancelable: true, altKey: alt }));",
        );
        let press = |alt: bool| {
            let _ = click.call2(&JsValue::NULL, &trigger, &alt.into());
        };
        let followed = |at: u32| relayed.get(at).as_string();

        press(false);
        assert_eq!(followed(0).as_deref(), Some("/account"));
        press(true);
        assert_eq!(followed(1).as_deref(), Some("/account?via"));
        settle_briefly().await;
        assert_eq!(
            trigger.get_attribute("href").as_deref(),
            Some("/account"),
            "the link is put back once the click has been followed"
        );
        // A signed-in cell goes to the account's settings, Option or not.
        let _ = trigger.set_attribute("href", "/settings");
        press(true);
        assert_eq!(followed(2).as_deref(), Some("/settings"));

        let _ = relay.call1(&JsValue::NULL, &JsValue::FALSE);
        bar.remove();
    }

    /// A bare settings page with no account here (just signed out, say)
    /// goes back to your spaces, and never raises the ceremony itself.
    #[dialog_common::test]
    async fn it_sends_an_unlinked_settings_page_back_to_the_spaces() {
        install_fake_host();
        install();
        let registers = record_bridge_calls("register");
        let navigations = record_bridge_calls("navigate");
        set_context(&[("origin", "https://tonk.test"), ("path", "/settings")]);
        let bar = document().create_element("nav").expect("bar");
        bar.set_class_name("hub-top");
        bar.set_inner_html(
            r#"<a data-account-trigger><span data-account-link data-state="loading"></span></a>"#,
        );
        document()
            .body()
            .expect("body")
            .append_child(&bar)
            .expect("attach");
        let host = account_settings(r#"<div class="pane" data-pane="account"></div>"#).await;
        settle_briefly().await;
        let registered = registers.length();
        let before = navigations.length();
        let registration = bar
            .query_selector("[data-account-link]")
            .expect("query")
            .expect("the link display");
        let _ = registration.set_attribute("data-state", "empty");
        settle_until(|| navigations.length() > before).await;
        assert_eq!(navigations.get(before).as_string().as_deref(), Some("/"));
        assert_eq!(
            registers.length(),
            registered,
            "no ceremony on a bare settings page"
        );
        assert_ne!(host.get_attribute("data-linking").as_deref(), Some("true"));
        set_context(&[("origin", "https://tonk.test"), ("path", "/")]);
        host.remove();
        bar.remove();
    }

    /// Switching to the spaces tab hides a standing ceremony and
    /// switching back shows it again; neither tears it down.
    #[dialog_common::test]
    async fn it_holds_the_ceremony_across_a_tab_switch() {
        install_fake_host();
        install();
        let calls = record_bridge_calls("register");
        set_context(&[("origin", "https://tonk.test"), ("path", "/account")]);
        let bar = document().create_element("nav").expect("bar");
        bar.set_class_name("hub-top");
        bar.set_inner_html(
            r#"<a data-account-trigger><span data-account-link data-state="empty"></span></a>"#,
        );
        document()
            .body()
            .expect("body")
            .append_child(&bar)
            .expect("attach");
        let host = account_settings(r#"<div class="pane" data-pane="account"></div>"#).await;
        settle_until(|| host.get_attribute("data-linking").as_deref() == Some("true")).await;
        let reason = |index: u32| -> String {
            let asked: serde_json::Value =
                serde_json::from_str(&calls.get(index).as_string().expect("a payload"))
                    .expect("json");
            asked["reason"].as_str().expect("a reason").to_owned()
        };
        let before = calls.length();
        move_context("/");
        settle_until(|| calls.length() > before).await;
        assert_eq!(reason(before), "suspend");
        assert_eq!(host.get_attribute("data-linking").as_deref(), Some("true"));
        let before = calls.length();
        move_context("/account");
        settle_until(|| calls.length() > before).await;
        assert_eq!(reason(before), "show");
        set_context(&[("origin", "https://tonk.test"), ("path", "/")]);
        host.remove();
        bar.remove();
    }

    /// Mount the settings panel's element with `markup` inside it.
    async fn account_settings(markup: &str) -> Element {
        install_fake_host();
        install();
        define_from_library(PROFILE_LIBRARY, "account-settings").await;
        let host = document().create_element("account-settings").expect("host");
        host.set_inner_html(markup);
        document()
            .body()
            .expect("body")
            .append_child(&host)
            .expect("attach");
        host
    }

    fn set_context(fields: &[(&str, &str)]) {
        let context = js_sys::Object::new();
        for (key, value) in fields {
            let _ = Reflect::set(&context, &(*key).into(), &(*value).into());
        }
        let _ = Reflect::set(&host_bridge(), &"context".into(), &context);
    }

    /// A terminal's request rides the location. The element reads it
    /// off the injected context (the guest's own location is
    /// about:srcdoc), shows the request pane, and copies the request
    /// onto the approve control so the click can assert it, with the
    /// callback base58-encoded the way the worker decodes it. Declining
    /// hands the terminal a deny on its own loopback callback.
    #[dialog_common::test]
    async fn it_reads_a_terminal_request_off_the_location_from_the_library() {
        let navigations = record_bridge_calls("navigate");
        set_context(&[
            ("origin", "https://tonk.test"),
            ("path", "/settings/link"),
            (
                "search",
                "?audience=did%3Akey%3AzTerminal&callback=http%3A%2F%2F127.0.0.1%3A4321%2F&name=e2e+terminal",
            ),
            ("hash", ""),
        ]);
        let host = account_settings(
            r#"<div class="pane" data-pane="account"></div><div class="pane" data-pane="link" hidden><b data-link-name></b><b data-link-account>person@example.com</b><button type="button" data-link-decline>decline</button><button type="button" data-link-approve data-audience="" data-callback="" data-name="" data-expected-account="">approve</button></div><p data-ceremony-status hidden></p>"#,
        ).await;
        settle_until(|| defined("account-settings")).await;
        settle_briefly().await;

        let link = host
            .query_selector("[data-pane=\"link\"]")
            .expect("query")
            .expect("the link pane");
        assert!(!link.has_attribute("hidden"), "the request pane is shown");
        let account = host
            .query_selector("[data-pane=\"account\"]")
            .expect("query")
            .expect("the account pane");
        assert!(
            account.has_attribute("hidden"),
            "and the account pane is not"
        );
        assert_eq!(text_of(&host, "[data-link-name]"), "e2e terminal");
        assert_eq!(
            text_of(&host, "[data-link-account]"),
            "person@example.com",
            "refresh preserves the email rendered by the registered account view"
        );
        let approve = host
            .query_selector("[data-link-approve]")
            .expect("query")
            .expect("the approve control");
        assert_eq!(
            approve.get_attribute("data-audience").as_deref(),
            Some("did:key:zTerminal")
        );
        assert_eq!(
            approve.get_attribute("data-callback").as_deref(),
            Some("VMK7D6XBoL4m6GErdKmWdY4t7ordCS"),
            "the callback is base58 over the URL"
        );
        assert_eq!(
            approve.get_attribute("data-name").as_deref(),
            Some("e2e terminal")
        );
        assert_eq!(
            approve.get_attribute("data-expected-account").as_deref(),
            Some(""),
            "a request naming no account leaves the field blank, which the click omits"
        );

        let decline = host
            .query_selector("[data-link-decline]")
            .expect("query")
            .expect("the decline control");
        fire(&decline, "click");
        settle_until(|| navigations.length() >= 1).await;
        assert_eq!(
            navigations.get(0).as_string().as_deref(),
            Some(
                "http://127.0.0.1:4321/#deny=declined+in+the+browser&redirect=https%3A%2F%2Ftonk.test%2Fsettings%2Flink"
            ),
            "declining answers the terminal on its callback and returns here"
        );
        set_context(&[
            ("origin", "https://tonk.test"),
            ("path", "/"),
            ("search", ""),
            ("hash", ""),
        ]);
    }

    /// A page on another deployment asks the way a terminal does, with an
    /// https callback. The pane uses the shared Tonk connection wording
    /// and request name; declining still answers the page on its own callback.
    #[dialog_common::test]
    async fn it_describes_a_web_connection_and_declines_on_its_callback() {
        let navigations = record_bridge_calls("navigate");
        let callback = "https://tonk.host/settings/link?via=https%3A%2F%2Ftonk.test&request=r1";
        let search = format!(
            "?audience=did%3Akey%3AzBrowser&callback={}&name=tonk.host",
            String::from(js_sys::encode_uri_component(callback))
        );
        set_context(&[
            ("origin", "https://tonk.test"),
            ("path", "/settings/link"),
            ("search", &search),
            ("hash", ""),
        ]);
        let host = account_settings(
            r#"<div class="pane" data-pane="account"></div><div class="pane" data-pane="link" hidden><b data-link-heading></b><b data-link-name></b><b data-link-account>person@example.com</b><p data-link-explanation></p><button type="button" data-link-decline>decline</button><button type="button" data-link-approve data-audience="" data-callback="" data-name="" data-expected-account="">approve</button></div><p data-ceremony-status hidden></p>"#,
        ).await;
        settle_until(|| defined("account-settings")).await;
        settle_briefly().await;

        // The task page's title and note are its markup's own words; the
        // pane fills in only what the request names.
        assert_eq!(text_of(&host, "[data-link-name]"), "tonk.host");
        assert_eq!(text_of(&host, "[data-link-account]"), "person@example.com");

        let decline = host
            .query_selector("[data-link-decline]")
            .expect("query")
            .expect("the decline control");
        fire(&decline, "click");
        settle_until(|| navigations.length() >= 1).await;
        assert_eq!(
            navigations.get(0).as_string().as_deref(),
            Some(
                "https://tonk.host/settings/link?via=https%3A%2F%2Ftonk.test&request=r1#deny=declined+in+the+browser&redirect=https%3A%2F%2Ftonk.test%2Fsettings%2Flink"
            ),
            "declining answers the page on its callback, keeping the request it named"
        );
        host.remove();
        set_context(&[
            ("origin", "https://tonk.test"),
            ("path", "/"),
            ("search", ""),
            ("hash", ""),
        ]);
    }

    /// The way back from another deployment: its answer rides the
    /// fragment, which only the page can read, so the pane hands the whole
    /// address to the worker as `sign-in-via-return`. Not before the
    /// display around it is bound: the binding that turns the event into
    /// `:tonk/finish-sign-in-via` is installed with it, and an answer handed
    /// over earlier is lost, leaving the page on "Signing in…" for good.
    /// Once: a re-render must not hand the same grant over twice.
    #[dialog_common::test]
    async fn it_hands_another_deployments_answer_to_the_worker_once_bound() {
        install_fake_host();
        install();
        define_from_library(PROFILE_LIBRARY, "account-settings").await;
        set_context(&[
            ("origin", "https://tonk.host"),
            ("path", "/settings/link"),
            ("search", "?via=https%3A%2F%2Ftonk.network&request=r1"),
            ("hash", "#authorize=abc"),
        ]);
        let display = document().create_element("tonk-display").expect("display");
        let host = document().create_element("account-settings").expect("host");
        host.set_inner_html(
            r#"<div class="pane" data-pane="account"></div><div class="pane" data-pane="via" hidden><b data-via-origin></b><button type="button" data-via-continue data-via="">continue</button><span hidden data-via-return></span></div><p data-ceremony-status hidden></p>"#,
        );
        display.append_child(&host).expect("nest");
        let answers = js_sys::Array::new();
        let recorded = answers.clone();
        let listener =
            Closure::<dyn FnMut(web_sys::CustomEvent)>::new(move |event: web_sys::CustomEvent| {
                let href = Reflect::get(&event.detail(), &"href".into()).unwrap_or_default();
                recorded.push(&href);
            });
        display
            .add_event_listener_with_callback(
                "sign-in-via-return",
                listener.as_ref().unchecked_ref(),
            )
            .expect("listen");
        document()
            .body()
            .expect("body")
            .append_child(&display)
            .expect("attach");
        settle_until(|| defined("account-settings")).await;
        settle_until(|| text_of(&host, "[data-ceremony-status]") == "Signing in…").await;

        let via = host
            .query_selector("[data-pane=\"via\"]")
            .expect("query")
            .expect("the via pane");
        assert!(!via.has_attribute("hidden"), "the via pane is shown");
        assert_eq!(text_of(&host, "[data-via-origin]"), "https://tonk.network");
        let go = host
            .query_selector("[data-via-continue]")
            .expect("query")
            .expect("the continue control");
        assert!(
            go.has_attribute("hidden"),
            "with an answer in hand there is nothing to continue"
        );
        settle_briefly().await;
        assert_eq!(
            answers.length(),
            0,
            "nothing is handed over before the binding that receives it exists"
        );

        let _ = display.set_attribute("data-bound", "");
        settle_until(|| answers.length() >= 1).await;
        assert_eq!(
            answers.get(0).as_string().as_deref(),
            Some(
                "https://tonk.host/settings/link?via=https%3A%2F%2Ftonk.network&request=r1#authorize=abc"
            ),
            "the worker gets the whole address, fragment and all"
        );

        let announce =
            js_sys::Function::new_no_args("window.dispatchEvent(new CustomEvent('tonk:context'));");
        let _ = announce.call0(&JsValue::NULL);
        settle_briefly().await;
        assert_eq!(
            answers.length(),
            1,
            "a re-render does not hand the grant over again"
        );

        let _ = display.remove_event_listener_with_callback(
            "sign-in-via-return",
            listener.as_ref().unchecked_ref(),
        );
        display.remove();
        set_context(&[
            ("origin", "https://tonk.test"),
            ("path", "/"),
            ("search", ""),
            ("hash", ""),
        ]);
    }

    /// Deleting asks first, in place: `delete account` steps aside, the
    /// question opens with focus on `keep account`, and the sentence counts
    /// what goes off the owned-space rows the view renders. `keep account`
    /// closes the question and puts `delete account` back.
    #[dialog_common::test]
    async fn it_asks_in_place_before_deleting_from_the_library() {
        set_context(&[
            ("origin", "https://tonk.test"),
            ("path", "/settings"),
            ("search", ""),
            ("hash", ""),
        ]);
        let host = account_settings(
            r#"<div class="pane" data-pane="account"><input data-settings-name value="Alex"><p data-delete-scope>loading</p><span data-delete-owned hidden><span data-owned-space>Welcome</span><span data-owned-space>Doomed Garden</span></span><button type="button" data-delete-account-open>delete account</button><div class="hub-ask" data-delete-ask hidden><p>Delete your account? This can’t be undone.</p><button type="button" data-ask-keep>keep account</button><button type="button" data-delete-account-submit data-email="owner@example.com">delete with passkey</button></div></div><p data-ceremony-status hidden></p>"#,
        ).await;
        settle_until(|| defined("account-settings")).await;
        settle_briefly().await;

        let opener = host
            .query_selector("[data-delete-account-open]")
            .expect("query")
            .expect("the opener");
        fire(&opener, "click");
        settle_briefly().await;
        assert_eq!(
            text_of(&host, "[data-delete-scope]"),
            "Deletes Alex, the 2 spaces you own."
        );
        let ask = host
            .query_selector("[data-delete-ask]")
            .expect("query")
            .expect("the ask");
        assert!(!ask.has_attribute("hidden"), "the question opens in place");
        assert!(opener.has_attribute("hidden"), "delete account steps aside");
        let submit = host
            .query_selector("[data-delete-account-submit]")
            .expect("query")
            .expect("the submit");
        assert!(
            !submit.has_attribute("disabled"),
            "the address is on it, so the answer is ready"
        );

        let keep = host
            .query_selector("[data-ask-keep]")
            .expect("query")
            .expect("the safe answer");
        fire(&keep, "click");
        settle_briefly().await;
        assert!(
            ask.has_attribute("hidden"),
            "keep account closes the question"
        );
        assert!(!opener.has_attribute("hidden"), "delete account comes back");
    }

    /// The ceremony row is worded for the person, and a terminal state
    /// stays on screen after the passkey cluster closes.
    #[dialog_common::test]
    async fn it_words_the_ceremony_row_from_the_library() {
        set_context(&[
            ("origin", "https://tonk.test"),
            ("path", "/settings"),
            ("search", ""),
            ("hash", ""),
        ]);
        let host = account_settings(
            r#"<div class="pane" data-pane="account"></div><p data-ceremony-status hidden></p><span data-rows></span><section data-account-sheet><h2 data-account-line>account settings</h2><span data-account-receipt hidden></span><button data-account-retry hidden>try again</button><button type="button" data-add-passkey>add a passkey</button></section>"#,
        ).await;
        settle_until(|| defined("account-settings")).await;
        settle_briefly().await;
        let rows = host
            .query_selector("[data-rows]")
            .expect("query")
            .expect("the rows slot");
        let status = host
            .query_selector("[data-ceremony-status]")
            .expect("query")
            .expect("the status line");

        // WEB-10: a result belonging to another approval must not be worded.
        rows.set_inner_html(
            r#"<span data-ceremony-row data-of="urn:tonk:approval:previous" data-ceremony="authorize-device" data-ceremony-state="done" data-ceremony-detail="" hidden></span>"#,
        );
        settle_briefly().await;
        assert!(status.has_attribute("hidden"));
        assert_eq!(text_of(&host, "[data-ceremony-status]"), "");

        rows.set_inner_html(
            r#"<span data-ceremony-row data-of="state:ceremony" data-ceremony="sign-in-via" data-ceremony-state="pending-ceremony" data-ceremony-detail="" hidden></span>"#,
        );
        settle_until(|| !status.has_attribute("hidden")).await;
        assert_eq!(
            text_of(&host, "[data-ceremony-status]"),
            "Signing in: waiting for passkey\u{2026}"
        );
        assert_eq!(
            host.get_attribute("data-ceremony-state").as_deref(),
            Some("pending-ceremony")
        );

        rows.set_inner_html(
            r#"<span data-ceremony-row data-of="state:ceremony" data-ceremony="sign-in-via" data-ceremony-state="refused" data-ceremony-detail="no passkey" hidden></span>"#,
        );
        settle_until(|| text_of(&host, "[data-ceremony-status]").contains("did not finish")).await;
        assert_eq!(
            text_of(&host, "[data-ceremony-status]"),
            "Signing in did not finish: no passkey"
        );

        // The cluster closing clears a transient line, not a verdict.
        fire(&window().expect("window"), "tonk:custody-closed");
        settle_briefly().await;
        assert_eq!(
            text_of(&host, "[data-ceremony-status]"),
            "Signing in did not finish: no passkey",
            "a refusal stays on screen after the cluster closes"
        );

        // Adding a passkey waits on its own button and answers in the
        // sheet's line, in the mock's words, with try again.
        let add = host
            .query_selector("[data-add-passkey]")
            .expect("query")
            .expect("the add button");
        // A row left from before a reload says nothing: the add it was
        // waiting on is over.
        rows.set_inner_html(
            r#"<span data-ceremony-row data-of="state:ceremony" data-ceremony="add-passkey" data-ceremony-state="pending-ceremony" data-ceremony-detail="" hidden></span>"#,
        );
        settle_briefly().await;
        assert!(
            add.get_attribute("aria-disabled").is_none(),
            "a pending add from before this page holds nothing"
        );
        add.dyn_ref::<web_sys::HtmlElement>()
            .expect("a button")
            .click();
        rows.set_inner_html(
            r#"<span data-ceremony-row data-of="state:ceremony" data-ceremony="add-passkey" data-ceremony-state="pending-ceremony" data-ceremony-detail="" hidden></span>"#,
        );
        settle_until(|| add.get_attribute("aria-disabled").as_deref() == Some("true")).await;
        assert!(
            status.has_attribute("hidden"),
            "adding a passkey says nothing on the ground between the sheets"
        );
        rows.set_inner_html(
            r#"<span data-ceremony-row data-of="state:ceremony" data-ceremony="add-passkey" data-ceremony-state="failed" data-ceremony-detail="cancelled" hidden></span>"#,
        );
        settle_until(|| text_of(&host, "[data-account-receipt]").contains("cancelled")).await;
        assert_eq!(
            text_of(&host, "[data-account-receipt]"),
            "The passkey prompt was cancelled, so nothing was added."
        );
        let retry = host
            .query_selector("[data-account-retry]")
            .expect("query")
            .expect("try again");
        assert!(!retry.has_attribute("hidden"), "try again is offered");
        assert!(
            add.get_attribute("aria-disabled").is_none(),
            "the button answers again"
        );
    }

    /// A `<notebook-save>` from the notebook library, wrapped around a
    /// stand-in notebook whose `<tonk-prose>` editor shows `markdown`.
    ///
    /// The stand-in carries only what the element reads: a `<tonk-prose>`
    /// inside a `<tonk-notebook>`, with the editor's live text as its
    /// `value` property. Returns the element and the editor.
    async fn notebook_save(markdown: &str) -> (Element, Element) {
        define_from_library(NOTEBOOK_LIBRARY, "notebook-save").await;
        let host = render("notebook-save").await;
        settle_until(|| {
            Reflect::get(&host, &"__keydown".into()).is_ok_and(|listener| listener.is_function())
        })
        .await;
        assert!(
            defined("notebook-save"),
            "the library definition of <notebook-save> was never installed"
        );
        host.set_inner_html("<tonk-notebook><tonk-prose></tonk-prose></tonk-notebook>");
        let prose = host
            .query_selector("tonk-prose")
            .expect("query")
            .expect("the editor");
        let _ = Reflect::set(&prose, &"value".into(), &markdown.into());
        (host, prose)
    }

    /// Press S with a modifier on `target`, and say whether the press was
    /// claimed (`defaultPrevented`). `platform` picks the platform's own
    /// save modifier (Cmd on macOS, Ctrl elsewhere); `false` picks the
    /// other one. `shift` adds Shift.
    fn press_s(target: &Element, platform: bool, shift: bool) -> bool {
        let press = js_sys::Function::new_with_args(
            "target, platform, shift",
            "const name = navigator.userAgentData?.platform || navigator.platform || '';
             const mac = /mac|iphone|ipad|ipod/i.test(name);
             const meta = platform === mac;
             const event = new KeyboardEvent('keydown', {
               key: 's', metaKey: meta, ctrlKey: !meta, shiftKey: shift,
               bubbles: true, cancelable: true, composed: true,
             });
             target.dispatchEvent(event);
             return event.defaultPrevented;",
        );
        press
            .call3(&JsValue::NULL, target, &platform.into(), &shift.into())
            .expect("press")
            .is_truthy()
    }

    /// Replace `window.showSaveFilePicker` with a recorder that accepts
    /// every save, and return the list of saves it has seen: each the
    /// `suggestedName`, the accepted extensions, and the text written.
    fn accept_picker() -> js_sys::Array {
        js_sys::Function::new_no_args(
            "const saves = [];
             window.showSaveFilePicker = async (options) => {
               const save = {
                 name: options.suggestedName,
                 accept: Object.values(options.types?.[0]?.accept ?? {}).flat().join(','),
                 text: null,
                 closed: false,
               };
               saves.push(save);
               return {
                 name: options.suggestedName,
                 createWritable: async () => ({
                   write: async (blob) => { save.text = await blob.text(); },
                   close: async () => { save.closed = true; },
                 }),
               };
             };
             return saves;",
        )
        .call0(&JsValue::NULL)
        .expect("install picker")
        .unchecked_into()
    }

    /// Replace `window.showSaveFilePicker` with one that refuses with a
    /// `DOMException` named `name`: `AbortError` is the person cancelling,
    /// `SecurityError` a frame the picker is not allowed in. An empty name
    /// removes the picker, as in a browser that has none.
    fn refuse_picker(name: &str) {
        js_sys::Function::new_with_args(
            "name",
            "window.showSaveFilePicker = name
               ? async () => { throw new DOMException('refused', name); }
               : undefined;",
        )
        .call1(&JsValue::NULL, &name.into())
        .expect("install picker");
    }

    /// Catch every `<a download>` clicked from now on, before the browser
    /// acts on it, and return the downloads: each the file name, the text
    /// its Blob URL holds, and whether the link was in the document.
    ///
    /// The element clicks a DETACHED link (a guest relays clicks on links in
    /// its document as navigation), so the click is caught on the anchor's
    /// own `click`, not by a listener somewhere up a tree it is not in.
    fn catch_downloads() -> js_sys::Array {
        js_sys::Function::new_no_args(
            "const downloads = [];
             const native = HTMLAnchorElement.prototype.__nativeClick
               ??= HTMLAnchorElement.prototype.click;
             HTMLAnchorElement.prototype.click = function () {
               if (!this.download) return native.call(this);
               const download = { name: this.download, text: null, attached: this.isConnected };
               downloads.push(download);
               fetch(this.href).then((r) => r.text()).then((text) => { download.text = text; });
             };
             return downloads;",
        )
        .call0(&JsValue::NULL)
        .expect("catch downloads")
        .unchecked_into()
    }

    /// Whether the `index`th download was clicked from inside the document.
    fn attached(list: &js_sys::Array, index: u32) -> bool {
        Reflect::get(&list.get(index), &"attached".into()).is_ok_and(|value| value.is_truthy())
    }

    /// A string field of the `index`th entry of `list`.
    fn entry(list: &js_sys::Array, index: u32, field: &str) -> Option<String> {
        Reflect::get(&list.get(index), &field.into())
            .ok()
            .and_then(|value| value.as_string())
    }

    /// The element's `fileName` method applied to `markdown`.
    fn file_name(host: &Element, markdown: &str) -> String {
        let method: js_sys::Function = Reflect::get(host, &"fileName".into())
            .expect("fileName")
            .dyn_into()
            .expect("fileName is a method");
        method
            .call1(host, &markdown.into())
            .expect("call fileName")
            .as_string()
            .expect("a file name")
    }

    /// The suggested file name is the notebook's leading heading, made
    /// safe to write on the common file systems, and `notebook.md` when
    /// there is no usable heading.
    #[wasm_bindgen_test::wasm_bindgen_test]
    async fn it_names_the_saved_file_from_the_notebook_heading_from_the_library() {
        let (host, _) = notebook_save("").await;
        let cases = [
            ("# Plans for Q3\n\nThe body.", "Plans for Q3.md"),
            ("\n\n  ## Closing hashes ##\nbody", "Closing hashes.md"),
            ("###### Six is a heading", "Six is a heading.md"),
            ("####### Seven is not", "notebook.md"),
            ("A paragraph first\n# Late heading", "notebook.md"),
            ("", "notebook.md"),
            ("#", "notebook.md"),
            ("# a/b: c*d?", "a b c d.md"),
            (
                "# <tag> \"quoted\" back\\slash|pipe",
                "tag quoted back slash pipe.md",
            ),
            ("# tab\there", "tab here.md"),
            ("# ..hidden..", "hidden.md"),
            ("# ///", "notebook.md"),
            ("# CON", "CON_.md"),
            ("# com1", "com1_.md"),
            ("# Café — notes", "Café — notes.md"),
        ];
        for (markdown, expected) in cases {
            assert_eq!(file_name(&host, markdown), expected, "for {markdown:?}");
        }
        assert_eq!(
            file_name(&host, &format!("# {}", "a".repeat(200))),
            format!("{}.md", "a".repeat(120)),
            "a long heading is cut to 120 characters"
        );
    }

    /// The save chord writes the editor's live text, exactly as shown,
    /// including an edit not yet committed, through the picker, under the
    /// heading's name. Only the platform's own modifier saves.
    #[wasm_bindgen_test::wasm_bindgen_test]
    async fn it_saves_the_editors_live_markdown_on_the_save_chord_from_the_library() {
        let shown =
            "# Plans\n\nFirst paragraph.\n\n```dialog\n(select (?n :notebook/title ?title))\n```\n";
        let (_host, prose) = notebook_save(shown).await;
        let saves = accept_picker();

        assert!(press_s(&prose, true, false), "the save chord is claimed");
        settle_until(|| entry(&saves, 0, "text").is_some()).await;
        assert_eq!(saves.length(), 1, "one press, one save");
        assert_eq!(entry(&saves, 0, "name").as_deref(), Some("Plans.md"));
        assert_eq!(entry(&saves, 0, "accept").as_deref(), Some(".md"));
        assert_eq!(
            entry(&saves, 0, "text").as_deref(),
            Some(shown),
            "the file holds the editor's text exactly"
        );
        settle_until(|| Reflect::get(&saves.get(0), &"closed".into()).is_ok_and(|v| v.is_truthy()))
            .await;
        assert!(
            Reflect::get(&saves.get(0), &"closed".into())
                .expect("closed")
                .is_truthy(),
            "the file is closed, so the write lands"
        );

        // Typing that has not been committed is in the editor's `value`
        // and nowhere else; the save reads it at the press.
        let edited = "# Plans, revised\n\nTyped but not committed.";
        let _ = Reflect::set(&prose, &"value".into(), &edited.into());
        assert!(press_s(&prose, true, false));
        settle_until(|| entry(&saves, 1, "text").is_some()).await;
        assert_eq!(
            entry(&saves, 1, "name").as_deref(),
            Some("Plans, revised.md")
        );
        assert_eq!(entry(&saves, 1, "text").as_deref(), Some(edited));

        assert!(
            !press_s(&prose, false, false),
            "the other platform's modifier is not the save chord"
        );
        assert!(
            !press_s(&prose, true, true),
            "Shift turns it into a different chord"
        );
        settle_briefly().await;
        assert_eq!(saves.length(), 2, "neither of those saved");
    }

    /// Without a usable picker (none at all, or one the frame is refused,
    /// as the sandboxed guest is) the save is a download of the same text
    /// under the same name, from a link that is not in the document, where
    /// the guest's link relay would take the click for navigation.
    #[wasm_bindgen_test::wasm_bindgen_test]
    async fn it_downloads_the_markdown_when_the_picker_is_unavailable_from_the_library() {
        let shown = "# Field notes\n\nStill typing";
        let (host, prose) = notebook_save(shown).await;
        let downloads = catch_downloads();

        refuse_picker("");
        assert!(press_s(&prose, true, false));
        settle_until(|| entry(&downloads, 0, "text").is_some()).await;
        assert_eq!(
            entry(&downloads, 0, "name").as_deref(),
            Some("Field notes.md")
        );
        assert_eq!(entry(&downloads, 0, "text").as_deref(), Some(shown));
        assert!(!attached(&downloads, 0), "the link is clicked detached");

        refuse_picker("SecurityError");
        assert!(press_s(&prose, true, false));
        settle_until(|| entry(&downloads, 1, "text").is_some()).await;
        assert_eq!(
            entry(&downloads, 1, "name").as_deref(),
            Some("Field notes.md")
        );
        assert_eq!(entry(&downloads, 1, "text").as_deref(), Some(shown));
        assert!(!attached(&downloads, 1));
        assert!(
            host.query_selector("a").expect("query").is_none(),
            "no link is left in the notebook"
        );
    }

    /// Cancelling the picker is the person's choice: nothing is saved and
    /// no download follows.
    #[wasm_bindgen_test::wasm_bindgen_test]
    async fn it_saves_nothing_when_the_picker_is_cancelled_from_the_library() {
        let (_host, prose) = notebook_save("# Kept to myself").await;
        let downloads = catch_downloads();
        refuse_picker("AbortError");
        assert!(press_s(&prose, true, false), "the chord is still claimed");
        settle_briefly().await;
        assert_eq!(downloads.length(), 0, "a cancel downloads nothing");
    }

    /// The chord is the notebook's only while the key reaches it: a press
    /// elsewhere on the page keeps the browser's own behaviour, and a press
    /// something inside already handled is left to that handler.
    #[wasm_bindgen_test::wasm_bindgen_test]
    async fn it_leaves_the_save_chord_alone_outside_the_notebook_from_the_library() {
        let (_host, prose) = notebook_save("# Mine").await;
        let saves = accept_picker();

        let outside = document().create_element("textarea").expect("textarea");
        document()
            .body()
            .expect("body")
            .append_child(&outside)
            .expect("attach");
        assert!(
            !press_s(&outside, true, false),
            "a press outside the notebook is not claimed"
        );

        let claim = Closure::<dyn FnMut(web_sys::Event)>::new(|event: web_sys::Event| {
            event.prevent_default();
        });
        let _ = prose.add_event_listener_with_callback("keydown", claim.as_ref().unchecked_ref());
        assert!(press_s(&prose, true, false), "the inner handler claimed it");
        settle_briefly().await;
        assert_eq!(
            saves.length(),
            0,
            "neither press saved: one was outside, one was the editor's"
        );
        let _ =
            prose.remove_event_listener_with_callback("keydown", claim.as_ref().unchecked_ref());
        outside.remove();
    }
}
