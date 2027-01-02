//! `<tonk-display model view entity with>`: shows a view of an entity, or of
//! a whole concept where no entity is named.
//!
//! The worker keeps the view and says what draws it (`crate::drawing`); this
//! element asks for it, puts it under one `<tonk-view>` child, and says how it
//! stands in `data-state`, which the styles and the embedder's `slot`
//! children go by. It reads no view and no fact.
//!
//! What it holds is drawn by the display around it: a slot's content, or the
//! element's attributes. That applier never writes the `<tonk-view>`, and this
//! one nothing beside it.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use custom_elements::CustomElement;
use js_sys::{Array, Function, Object, Reflect};
use serde::Deserialize;
use tonk_common::diagnostics::{self, names};
use tonk_host::bridge;
use tonk_host::consumer::{self as host_consumer, Subscription};
use tonk_host::error::{ErrorDetail, ErrorKind};
use tonk_host::install_depth_annotator;
use tonk_host::location::Location;
use tonk_host::waits;
use wasm_bindgen::{JsCast, JsValue, closure::Closure};
use wasm_bindgen_futures::{JsFuture, spawn_local};
use web_sys::{CustomEvent, CustomEventInit, Element, HtmlElement, window};

use crate::drawing::{self, Drawn, Events, Page, Place};
use crate::notation_format;
use crate::state::{self, Facts, State};

/// Set on the element once a view was asked for and answered: its handlers
/// are there. `<page-mount>` and the account's pages of the library wait for
/// it.
const BOUND: &str = "data-bound";

/// Says what became of something the person did, where it wasn't saved or may
/// not have been, on the form it was done in or on the display: the styles
/// show it. It goes once they do something more.
const REFUSED: &str = "data-refused";

/// Marks a display keeping what it showed until its new entity answers.
const HOLDING: &str = "data-tonk-display-holding";

/// How long a display keeps showing the entity it was pointed away from
/// while the new one has not answered. Past it the display empties and
/// shows that it is loading, so an entity that never answers does not
/// leave stale, inert content up for good.
const HOLD_LIMIT_MS: i32 = 10_000;

/// How long a display keeps what it showed when the first answer of a worker
/// that may have restarted draws nothing: it may not have back yet what a tab
/// gives it, such as where the tab is.
const RECONNECT_GRACE_MS: i32 = 5_000;

struct Inner {
    /// The element left the page: nothing under way may touch it.
    disposed: bool,
    /// Counts what this display was asked to show. What is under way for an
    /// earlier one is let go.
    asked: u64,
    /// Counts the answers, so one that is held back is dropped for a later.
    answers: u64,
    /// The last answer drew nothing and is held back.
    held: bool,
    /// What is shown was asked for again: its next first answer is as one
    /// after a reconnect.
    again: bool,
    subscription: Option<Subscription>,
    page: Option<Page>,
    /// What the view's handlers send.
    events: Option<Events>,
    depth_annotator: Option<tonk_host::DepthAnnotator>,
    /// The display keeps what it shows, inert, until its new entity answers.
    holding: bool,
    /// Why the view draws nothing, where the worker said it.
    undrawn: Option<Facts>,
    /// Whether what is drawn stands for a view the branch doesn't hold.
    default: bool,
    /// Whether events that wait are left to be sent should the page go, and
    /// what they are left by.
    left: bool,
    key: String,
    /// What was left as it went on to another view, until the event on its way
    /// then is answered.
    parted: Option<Rc<Parted>>,
}

/// What a display left of a view that it shows no more, to be sent should the
/// page go: until this is dropped, as what the display sent was answered.
struct Parted {
    host: Element,
    key: String,
    /// The worker keeps the view as long.
    _subscription: Option<Subscription>,
}

impl Drop for Parted {
    fn drop(&mut self) {
        host_consumer::leave(&self.host, &self.key, &[]);
    }
}

type Shared = Rc<RefCell<Inner>>;

/// What a display leaves its events by, which no other of the page has.
fn key() -> String {
    thread_local! {
        static DISPLAYS: Cell<u64> = const { Cell::new(0) };
    }
    DISPLAYS.replace(DISPLAYS.get() + 1).to_string()
}

/// What the element asks for, by its attributes.
struct Shown {
    model: String,
    view: Option<String>,
    entity: Option<String>,
    /// The relation the view is held under, where the model does not say it.
    relation: Option<String>,
    /// Whether it says why nothing is drawn of the entity. What the embedder
    /// put in its place is shown instead.
    why: bool,
}

impl Shown {
    fn of(host: &Element) -> Result<Shown, ErrorDetail> {
        let named = |name| host.get_attribute(name).filter(|value| !value.is_empty());
        let entity = named("entity");
        if entity
            .as_deref()
            .is_some_and(|entity| !entity.contains(':'))
        {
            return Err(ErrorDetail::new(
                ErrorKind::Descriptor,
                "`entity` must be an entity URI (contain `:`)",
            ));
        }
        let model = named("model").ok_or_else(|| {
            ErrorDetail::new(
                ErrorKind::Descriptor,
                "<tonk-display> requires a `model` attribute",
            )
        })?;
        Ok(Shown {
            model: model.trim_start_matches(':').to_owned(),
            view: named("view"),
            why: entity.is_some() && !state::has_slot(host, State::NoEntity),
            entity,
            relation: named("relation"),
        })
    }

    /// The view's name: `ui` of an entity and `directory` of a concept,
    /// where the element names none.
    fn view(&self) -> &str {
        match (&self.view, &self.entity) {
            (Some(view), _) => view,
            (None, Some(_)) => "ui",
            (None, None) => "directory",
        }
    }

    /// As the worker is asked for it.
    fn asked(&self) -> JsValue {
        let asked = Object::new();
        let set = |name: &str, value: &JsValue| {
            let _ = Reflect::set(&asked, &name.into(), value);
        };
        set("model", &self.model.as_str().into());
        set("view", &self.view().into());
        if let Some(entity) = &self.entity {
            set("entity", &entity.as_str().into());
        }
        if let Some(relation) = &self.relation {
            set("relation", &relation.as_str().into());
        }
        if self.why {
            set("why", &JsValue::TRUE);
        }
        set("wire", &dialog_html::wire::VERSION.into());
        asked.into()
    }
}

/// One frame of the stream.
enum Frame {
    /// What to apply after the first `from` operations of telling `nonce`.
    Ops {
        nonce: String,
        from: usize,
        ops: Array,
        /// They begin what stands for a view the branch doesn't hold.
        default: bool,
    },
    /// The branch doesn't declare the concept, or the view, yet; with what the
    /// concept says of the entity.
    Absent(String, Option<Facts>),
    /// Why the view of the entity draws nothing.
    Undrawn(Facts),
    /// The view is there and can't be drawn, for these reasons.
    Refused(Vec<String>),
}

impl Frame {
    fn read(frame: &JsValue) -> Option<Frame> {
        let field = |name: &str| {
            let value = Reflect::get(frame, &name.into()).ok()?;
            (!value.is_undefined()).then_some(value)
        };
        if let Some(ops) = field("ops") {
            return Some(Frame::Ops {
                nonce: field("nonce")?.as_string()?,
                from: field("from")?.as_f64()? as usize,
                ops: ops.dyn_into().ok()?,
                default: field("default").is_some_and(|default| default.is_truthy()),
            });
        }
        if let Some(absent) = field("absent") {
            let facts = field("facts").and_then(|facts| serde_wasm_bindgen::from_value(facts).ok());
            return Some(Frame::Absent(absent.as_string()?, facts));
        }
        if let Some(undrawn) = field("undrawn") {
            let facts = serde_wasm_bindgen::from_value(undrawn).ok()?;
            return Some(Frame::Undrawn(facts));
        }
        let said: Array = field("refused")?.dyn_into().ok()?;
        let message = |said: JsValue| {
            let said = Reflect::get(&said, &"message".into()).unwrap_or(said);
            said.as_string()
        };
        Some(Frame::Refused(said.iter().filter_map(message).collect()))
    }
}

/// The custom element.
#[derive(Default)]
pub struct TonkDisplay {
    inner: RefCell<Option<Shared>>,
}

impl CustomElement for TonkDisplay {
    fn shadow() -> bool {
        false
    }

    fn observed_attributes() -> &'static [&'static str] {
        &["entity", "model", "view", "relation"]
    }

    fn inject_children(&mut self, _this: &HtmlElement) {}

    fn connected_callback(&mut self, this: &HtmlElement) {
        let host: Element = this.clone().into();
        state::set(&host, State::Loading);
        let state = Rc::new(RefCell::new(Inner {
            disposed: false,
            asked: 0,
            answers: 0,
            held: false,
            again: false,
            subscription: None,
            page: None,
            events: None,
            // Whatever a consumer inside this one asks is one level deeper.
            depth_annotator: Some(install_depth_annotator(&host)),
            holding: false,
            undrawn: None,
            default: false,
            left: false,
            key: key(),
            parted: None,
        }));
        let acted = {
            let host = host.clone();
            move || {
                let _ = host.remove_attribute(REFUSED);
                let forms = format!("form[{REFUSED}]");
                while let Ok(Some(form)) = host.query_selector(&forms) {
                    let _ = form.remove_attribute(REFUSED);
                }
            }
        };
        let events = Events::new(acted, {
            let host = host.clone();
            let state = Rc::downgrade(&state);
            move || {
                if let Some(state) = state.upgrade() {
                    send_events(&host, &state);
                }
            }
        });
        state.borrow_mut().events = Some(events);
        install_methods(&host, &state);
        *self.inner.borrow_mut() = Some(state.clone());
        ask(&host, &state);
    }

    fn disconnected_callback(&mut self, this: &HtmlElement) {
        let Some(state) = self.inner.borrow_mut().take() else {
            return;
        };
        // The worker keeps the view until it has heard what still waited.
        let subscription = state.borrow_mut().subscription.take();
        leave(&this.clone().into(), &state, subscription);
        let events = {
            let mut inner = state.borrow_mut();
            inner.disposed = true;
            inner.depth_annotator.take();
            // The element may come back, and draws anew then.
            if let Some(page) = inner.page.take() {
                page.root.remove();
            }
            inner.events.take()
        };
        let _ = this.remove_attribute(BOUND);
        if let Some(events) = events {
            events.dropped();
        }
    }

    fn attribute_changed_callback(
        &mut self,
        this: &HtmlElement,
        name: String,
        old: Option<String>,
        new: Option<String>,
    ) {
        if old == new {
            return;
        }
        let Some(state) = self.inner.borrow().clone() else {
            return;
        };
        let host: Element = this.clone().into();
        // What still waits was done in what is shown until now, and is of that:
        // the next view sends nothing like it.
        let subscription = state.borrow_mut().subscription.take();
        leave(&host, &state, subscription);
        let named =
            |value: &Option<String>| value.as_deref().is_some_and(|value| !value.is_empty());
        // Another entity of the same concept is drawn by the same view: what
        // stands is kept, inert, until the new one is there to replace it.
        if name == "entity" && named(&old) && named(&new) && hold(&host, &state) {
            limit_hold(&host, &state);
        } else {
            clear(&host, &state, names::DISPLAY_REMOVED_RESTART);
            state::set(&host, State::Loading);
        }
        ask(&host, &state);
    }
}

/// Public entry point: registers the element with the page.
pub fn register() {
    let Some(window) = window() else { return };
    if !window.custom_elements().get("tonk-display").is_undefined() {
        return;
    }
    TonkDisplay::define("tonk-display");
}

/// Put on the element the methods the host calls with what comes in.
fn install_methods(host: &Element, state: &Shared) {
    type Handler = fn(&Element, &Shared, JsValue, JsValue);
    let methods: [(&str, Handler); 3] = [
        ("draw", on_draw),
        ("error", on_error),
        ("notice", on_notice),
    ];
    for (name, handler) in methods {
        let (element, state) = (host.clone(), Rc::downgrade(state));
        let method = Closure::<dyn Fn(JsValue, JsValue)>::new(move |payload, opts| {
            if let Some(state) = state.upgrade() {
                handler(&element, &state, payload, opts);
            }
        });
        let _ = Reflect::set(host, &name.into(), &method.into_js_value());
    }
}

/// Ask the worker for the view the element names now.
fn ask(host: &Element, state: &Shared) {
    let asked = {
        let mut inner = state.borrow_mut();
        inner.asked += 1;
        // One that is held back was of what was asked for before.
        inner.answers += 1;
        inner.held = false;
        inner.again = false;
        inner.subscription.take();
        inner.asked
    };
    let shown = match Shown::of(host) {
        Ok(shown) => shown,
        Err(error) => return fail(host, state, error),
    };
    let _ = host.set_attribute("data-view-facet", shown.view());
    if renders_itself(host, &shown.model, shown.view(), shown.entity.as_deref()) {
        return fall_back(host, state);
    }
    let (host, state) = (host.clone(), state.clone());
    spawn_local(async move {
        // Attributes set one after another, as a tab's model and relation are,
        // are asked for once, by the last.
        if state.borrow().asked != asked {
            return;
        }
        let answer = host_consumer::draw_claimed(&host, &shown.asked()).await;
        let current = {
            let inner = state.borrow();
            !inner.disposed && inner.asked == asked
        };
        match answer {
            // One no longer wanted ends as it is let go here.
            Ok(subscription) if current => state.borrow_mut().subscription = Some(subscription),
            Err(error) if current => fail(&host, &state, error),
            _ => {}
        }
    });
}

/// Ask anew for what is shown: the worker keeps it no more, or it is not what
/// the worker takes it for.
fn ask_again(host: &Element, state: &Shared) {
    ask(host, state);
    state.borrow_mut().again = true;
}

/// `draw(frame, { reconnect })`: what the stream says next.
fn on_draw(host: &Element, state: &Shared, frame: JsValue, opts: JsValue) {
    let Some(frame) = Frame::read(&frame) else {
        let error = "the worker's answer is none this page knows";
        return fail(host, state, ErrorDetail::new(ErrorKind::Parse, error));
    };
    let answer = {
        let mut inner = state.borrow_mut();
        // Why nothing is drawn goes with the answer that drew nothing.
        if !matches!(frame, Frame::Undrawn(_)) {
            inner.answers += 1;
            inner.held = false;
        }
        inner.answers
    };
    match frame {
        Frame::Ops {
            nonce,
            from: 0,
            ops,
            default,
        } => {
            let again = {
                let mut inner = state.borrow_mut();
                inner.default = default;
                std::mem::take(&mut inner.again)
            };
            let reconnect = again
                || Reflect::get(&opts, &"reconnect".into()).is_ok_and(|flag| flag.is_truthy());
            if let Err(error) = begin(host, state, nonce, &ops, reconnect.then_some(answer)) {
                fail(host, state, error);
            }
        }
        Frame::Ops {
            nonce, from, ops, ..
        } => {
            let follows = {
                let here = Place { nonce, after: from };
                let inner = state.borrow();
                inner.page.as_ref().is_some_and(|page| page.place == here)
            };
            let applied = match follows {
                true => write(host, state, |page| page.apply(&ops)),
                false => {
                    let gap = "what draws the view has a gap";
                    Err(ErrorDetail::new(ErrorKind::Parse, gap))
                }
            };
            if let Err(error) = applied {
                // The page is no longer what the worker takes it for.
                tonk_common::log!("<tonk-display> asks again: {}", error.message);
                ask_again(host, state);
            }
        }
        Frame::Undrawn(facts) => {
            let held = {
                let mut inner = state.borrow_mut();
                inner.undrawn = Some(facts);
                inner.held
            };
            if !held {
                settled(host, state);
            }
        }
        Frame::Absent(what, facts) => {
            clear(host, state, names::DISPLAY_REMOVED_VIEW_ABSENT);
            let _ = host.set_attribute(BOUND, "");
            let Ok(shown) = Shown::of(host) else { return };
            if what == "model" {
                let missing = notation_format::missing_concept(&shown.model);
                state::set_absence(host, State::NoModel, "Model not found", &missing);
            } else if let Some(facts) = facts {
                state::set_default_view(host, &facts);
            } else {
                fall_back(host, state);
            }
        }
        Frame::Refused(said) => {
            let error = ErrorDetail::new(ErrorKind::Descriptor, said.join("\n"));
            fail(host, state, error);
        }
    }
}

/// The first of a telling: the view drawn whole. `reconnected` is the answer
/// it is, where it is the first after a reconnect or of what was asked for
/// again.
fn begin(
    host: &Element,
    state: &Shared,
    nonce: String,
    ops: &Array,
    reconnected: Option<u64>,
) -> Result<(), ErrorDetail> {
    let shows = {
        let inner = state.borrow();
        !inner.holding && inner.page.as_ref().is_some_and(|page| !page.is_empty())
    };
    let Some(answer) = reconnected.filter(|_| shows && drawing::draws_nothing(ops)) else {
        return tell(host, state, nonce, ops, shows);
    };
    diagnostics::count(names::DISPLAY_ENTITY_HELD);
    state.borrow_mut().held = true;
    let (host, state, ops) = (host.clone(), state.clone(), ops.clone());
    spawn_local(async move {
        sleep(RECONNECT_GRACE_MS).await;
        let current = {
            let mut inner = state.borrow_mut();
            let current = !inner.disposed && inner.answers == answer;
            inner.held &= !current;
            current
        };
        if current && let Err(error) = tell(&host, &state, nonce, &ops, true) {
            fail(&host, &state, error);
        }
    });
    Ok(())
}

/// Draw the telling `nonce`: in the page that stands, where that `shows` this
/// same view, and in a new one otherwise.
fn tell(
    host: &Element,
    state: &Shared,
    nonce: String,
    ops: &Array,
    shows: bool,
) -> Result<(), ErrorDetail> {
    if shows {
        return write(host, state, |page| page.retell(nonce, ops));
    }
    let Some(events) = state.borrow().events.clone() else {
        return Ok(());
    };
    let document = host
        .owner_document()
        .ok_or_else(|| ErrorDetail::new(ErrorKind::Descriptor, "no document"))?;
    let shown = Shown::of(host)?;
    let root = drawing::root(&document)?;
    stamp_model_chain(
        host,
        &root,
        &shown.model,
        shown.view(),
        shown.entity.as_deref(),
    );
    let context = host
        .get_attribute("with")
        .filter(|with| !with.is_empty() && !with.contains('{'));
    events.draws(Drawn {
        asked: shown.asked(),
        tab: tab(host),
    });
    let page = Page::draw(root, nonce, ops, context.as_deref(), &events)?;
    stand(host, state, page);
    Ok(())
}

/// Have `written` write in the page. The page is out of `state` meanwhile:
/// an element that is put in it may act at once, sending an event of the view
/// or changing what this display is to show.
fn write(
    host: &Element,
    state: &Shared,
    written: impl FnOnce(&mut Page) -> Result<(), ErrorDetail>,
) -> Result<(), ErrorDetail> {
    let (asked, page) = {
        let mut inner = state.borrow_mut();
        (inner.asked, inner.page.take())
    };
    let Some(mut page) = page else {
        return Ok(());
    };
    let done = written(&mut page);
    {
        let mut inner = state.borrow_mut();
        // What the tab shows is told after the tab is.
        if let Some(events) = &inner.events {
            events.tab_is(tab(host));
        }
        if inner.disposed || inner.asked != asked {
            drop(inner);
            page.root.remove();
            return Ok(());
        }
        inner.page = Some(page);
    }
    done?;
    settled(host, state);
    // What was fired while the page was being written waits still.
    send_events(host, state);
    Ok(())
}

/// Put `page` where the one before it stood.
fn stand(host: &Element, state: &Shared, page: Page) {
    let root = page.root.clone();
    let before = {
        let mut inner = state.borrow_mut();
        if std::mem::take(&mut inner.holding) {
            diagnostics::count(names::DISPLAY_KEPT_RESTART);
        }
        inner.page.replace(page)
    };
    end_hold(host);
    // Nothing is borrowed here: what is drawn may ask as soon as it stands.
    match before {
        Some(before) => {
            let _ = before.root.replace_with_with_node_1(&root);
        }
        None => {
            let _ = host.append_child(&root);
        }
    }
    if !root.is_connected() {
        let _ = host.append_child(&root);
    }
    let _ = host.set_attribute(BOUND, "");
    settled(host, state);
    dispatch(host, "tonk-display:bound", &JsValue::from_str("ok"));
}

/// The page applied something: say how it stands, and let what waited for
/// it go on.
fn settled(host: &Element, state: &Shared) {
    let (empty, place, events) = {
        let inner = state.borrow();
        let Some(page) = &inner.page else { return };
        (page.is_empty(), page.place.clone(), inner.events.clone())
    };
    let entity = host
        .get_attribute("entity")
        .filter(|entity| !entity.is_empty());
    if !empty {
        state.borrow_mut().undrawn = None;
    }
    let (undrawn, default) = {
        let inner = state.borrow();
        (inner.undrawn.clone(), inner.default)
    };
    match (empty, entity, undrawn) {
        (false, ..) if default => state::set(host, State::DefaultView),
        (false, ..) => state::set(host, State::Ready),
        (true, None, _) => state::set(host, State::Empty),
        (true, Some(_), Some(facts)) => state::set_undrawn(host, &facts),
        (true, Some(entity), None) => {
            let model = host.get_attribute("model").unwrap_or_default();
            let model = model.trim_start_matches(':');
            let none = Default::default();
            let bare = notation_format::fact(&entity, Some(model), &none, &Default::default());
            state::set_absence(host, State::NoEntity, "Not found", &bare.text());
        }
    }
    if let Some(events) = events {
        events.moved(Some(&place));
    }
}

/// Send at once what still waits: the display goes, or on to another view, and
/// holds its `subscription` until each was answered.
///
/// Each is left as well until it was answered. What a page asks for is lost if
/// a page above it goes first.
fn leave(host: &Element, state: &Shared, subscription: Option<Subscription>) {
    let (leaving, sent) = {
        let inner = state.borrow();
        let sent = inner.events.as_ref().and_then(Events::on_its_way);
        let leaving = match (&inner.page, &inner.events) {
            (Some(page), Some(events)) => events.leaving(&page.place),
            _ => Vec::new(),
        };
        (leaving, sent.filter(|_| inner.parted.is_none()))
    };
    if leaving.is_empty() && sent.is_none() {
        return;
    }
    let on_its_way = sent.is_some();
    let events = leaving.iter().map(|event| event.event.clone());
    let events: Vec<_> = sent.into_iter().chain(events).collect();
    let parted = {
        let mut inner = state.borrow_mut();
        inner.left = false;
        Rc::new(Parted {
            host: host.clone(),
            key: std::mem::replace(&mut inner.key, key()),
            _subscription: subscription,
        })
    };
    host_consumer::leave(host, &parted.key, &events);
    if on_its_way {
        state.borrow_mut().parted = Some(parted.clone());
    }
    for event in leaving {
        let (host, parted) = (host.clone(), parted.clone());
        spawn_local(async move {
            let answer = host_consumer::fire(&host, &event.event).await;
            event.answered(answer.is_ok_and(|(status, _)| (200..300).contains(&status)));
            drop(parted);
        });
    }
}

/// Where the tab is, for a `host` that shows something of the branch the tab
/// does; `undefined` otherwise, as what it shows depends on no tab then.
fn tab(host: &Element) -> JsValue {
    let place = || {
        let read = |with: String| with.parse::<Location>().ok();
        let pinned = read(bridge::context_field("with")?)?;
        let with = host.get_attribute("with").filter(|with| !with.is_empty());
        if with.is_some_and(|with| read(with).is_none_or(|with| !with.same_reach(&pinned))) {
            return None;
        }
        let tab = Object::new();
        for (name, value) in [("site", "site"), ("path", "route")] {
            let value = bridge::context_field(value)?;
            Reflect::set(&tab, &name.into(), &value.into()).ok()?;
        }
        Some(tab.into())
    };
    place().unwrap_or(JsValue::UNDEFINED)
}

/// Say `what` became of something the person did. In the log alone nobody
/// reads that it wasn't saved.
fn refuse(on: &Element, what: &str) {
    tonk_common::log!("<tonk-display> {what}");
    let _ = on.set_attribute(REFUSED, what);
}

/// Send what the view's handlers read, one at a time.
fn send_events(host: &Element, state: &Shared) {
    send_event(host, state);
    leave_unanswered(host, state);
}

/// Leave what isn't answered to be sent should the page go. The worker takes
/// one that reaches it twice once.
fn leave_unanswered(host: &Element, state: &Shared) {
    let (key, unsent) = {
        let inner = state.borrow();
        let Some(events) = &inner.events else { return };
        let mut unsent: Vec<_> = events.on_its_way().into_iter().collect();
        // It is left with the view it was of.
        if inner.parted.is_some() {
            unsent.clear();
        }
        if let Some(page) = &inner.page {
            unsent.extend(events.unsent(&page.place));
        }
        if unsent.is_empty() && !inner.left {
            return;
        }
        (inner.key.clone(), unsent)
    };
    state.borrow_mut().left = !unsent.is_empty();
    host_consumer::leave(host, &key, &unsent);
}

fn send_event(host: &Element, state: &Shared) {
    let (event, events) = {
        let inner = state.borrow();
        let (Some(page), Some(events)) = (&inner.page, inner.events.clone()) else {
            return;
        };
        let Some(event) = events.next(&page.place) else {
            return;
        };
        (event, events)
    };
    let (host, state) = (host.clone(), state.clone());
    spawn_local(async move {
        let answer = host_consumer::fire(&host, &event).await;
        let on = events.said_on(&host);
        let parted = state.borrow_mut().parted.take();
        drop(parted);
        let (status, answer) = match answer {
            Ok(answer) => answer,
            Err(error) => {
                refuse(&on, "This may not have been saved.");
                events.failed();
                leave_unanswered(&host, &state);
                return dispatch_error(&host, &error);
            }
        };
        let field = |name: &str| Reflect::get(&answer, &name.into()).unwrap_or(JsValue::UNDEFINED);
        let refused = field("refused").as_string();
        if let Some(refused) = &refused {
            refuse(&on, &format!("This was not saved: {refused}"));
        }
        match (field("nonce").as_string(), field("upto").as_f64()) {
            (Some(nonce), Some(upto)) => {
                let until = Place {
                    nonce,
                    after: upto as usize,
                };
                let at = state.borrow().page.as_ref().map(|page| page.place.clone());
                // It was drawn for this event alone, unless the page has been
                // told another meanwhile.
                let gone = field("gone").is_truthy()
                    && at.as_ref().is_some_and(|at| at.nonce == until.nonce);
                if gone {
                    events.let_go();
                }
                events.answered(until, refused.is_some(), at.as_ref());
                if gone && !state.borrow().disposed {
                    ask_again(&host, &state);
                }
                leave_unanswered(&host, &state);
            }
            // The worker keeps this view no more, and did nothing: it is asked
            // for again, and the event goes by what it is then.
            _ if status == 404 => {
                if !events.returned() {
                    refuse(&on, "This was not saved.");
                }
                if !state.borrow().disposed {
                    // What came back is left as what waits is, and what was let
                    // go is not left.
                    send_events(&host, &state);
                    ask_again(&host, &state);
                }
            }
            _ => {
                refuse(&on, "This may not have been saved.");
                events.failed();
                leave_unanswered(&host, &state);
                let said = answer.as_string().unwrap_or_default();
                dispatch_error(&host, &ErrorDetail::http(status, said));
            }
        }
    });
}

/// `error(detail)`: a transport that is tried again keeps what is shown, and
/// says it is offline; what won't change by itself takes its place.
fn on_error(host: &Element, state: &Shared, payload: JsValue, _opts: JsValue) {
    #[derive(Default, Deserialize)]
    struct Detail {
        #[serde(default)]
        kind: String,
        #[serde(default)]
        message: String,
        #[serde(default)]
        status: Option<u16>,
    }
    let detail: Detail = serde_wasm_bindgen::from_value(payload).unwrap_or_default();
    let error = match (detail.status, detail.kind.as_str()) {
        (Some(status), _) => ErrorDetail::http(status, detail.message),
        (None, "upgrade") => ErrorDetail::new(ErrorKind::Upgrade, detail.message),
        (None, _) => ErrorDetail::new(ErrorKind::Network, detail.message),
    };
    if loud(&error) == State::Offline {
        state::set(host, State::Offline);
        return dispatch_error(host, &error);
    }
    fail(host, state, error);
}

/// `notice({ control })`: something about the stream. `upgrading` says the
/// worker moves the branch to this release's format before it answers.
/// `waits-for-connection` says that it can't before it has reached the server,
/// `waits-for-access` that this device has no proof for it yet,
/// `earlier-release` that nobody asked for it, and `update-needed` that a
/// later version of tonk moved it on its server.
/// `pending` says the branch is not here yet: what is shown stays, and a
/// display with nothing shows that there is no such concept, which is where
/// an embedder says that the space is on its way.
fn on_notice(host: &Element, state: &Shared, payload: JsValue, _opts: JsValue) {
    let control = Reflect::get(&payload, &"control".into()).ok();
    match control.and_then(|control| control.as_string()).as_deref() {
        Some("upgrading") => state::set_upgrading(host),
        // What another page left, which was refused when it was gone.
        Some("unsaved") => {
            let field = |name: &str| Reflect::get(&payload, &name.into()).ok()?.as_string();
            let Some(said) = field("reason") else { return };
            // One of its own that it is about to send again isn't lost yet.
            let holds = |event: String| {
                let inner = state.borrow();
                inner
                    .events
                    .as_ref()
                    .is_some_and(|events| events.holds(&event))
            };
            if field("event").is_some_and(holds) {
                return;
            }
            // Each of several is said, and the same words once.
            match host.get_attribute(REFUSED) {
                Some(before) if before.lines().any(|line| line == said) => {}
                Some(before) => refuse(host, &format!("{before}\n{said}")),
                None => refuse(host, &said),
            }
        }
        Some("pending") if state.borrow().page.is_none() => {
            let model = host.get_attribute("model").unwrap_or_default();
            let missing = notation_format::missing_concept(model.trim_start_matches(':'));
            state::set_absence(host, State::NoModel, "Model not found", &missing);
        }
        control => {
            let waits = |control| waits::of_shown(control, host.get_attribute("with"));
            if let Some(waits) = control.and_then(waits) {
                wait(host, state, waits);
            }
        }
    }
}

/// Say what the space waits for, and offer what a person can do about it.
fn wait(host: &Element, state: &Shared, waits: &waits::Waits) {
    let Some(callout) = state::set_waiting(host, waits) else {
        return;
    };
    let may_move = waits::may_move();
    let choices = waits.choices.iter();
    for &(label, choice) in choices.filter(|(_, choice)| choice.is_none() || may_move) {
        let (host, state) = (host.clone(), state.clone());
        let pressed = Closure::once_into_js(move || {
            let Some(choice) = choice else {
                // Asked again, the worker tries the server at once.
                return ask(&host, &state);
            };
            spawn_local(async move {
                if let Err(error) = host_consumer::move_space(&host, choice).await {
                    fail(&host, &state, error);
                }
            });
        });
        state::add_button(&callout, label, pressed.unchecked_ref());
    }
}

/// The concept is there and has no such view, and no entity was named whose
/// facts could stand in its place.
fn fall_back(host: &Element, state: &Shared) {
    let Ok(shown) = Shown::of(host) else { return };
    clear(host, state, names::DISPLAY_REMOVED_VIEW_ABSENT);
    let missing = notation_format::missing_view(&shown.model, shown.view());
    state::set_absence(host, State::NoView, "View not found", &missing);
}

/// Show `error` in place of the view.
fn fail(host: &Element, state: &Shared, error: ErrorDetail) {
    clear(host, state, names::DISPLAY_REMOVED_ERROR);
    let loud = loud(&error);
    state::set_error(
        host,
        loud,
        state::state_title(loud, error.kind),
        &error.message,
    );
    dispatch_error(host, &error);
}

/// How an error stands. The status says which failure of the network it is:
/// `403` that this device may not read the branch, `404` that there is no
/// such repository here. Anything else is `offline`, which is tried again.
fn loud(error: &ErrorDetail) -> State {
    match (error.kind, error.status) {
        (ErrorKind::Network, Some(403)) => State::Unauthorized,
        (ErrorKind::Network, Some(404)) => State::Unknown,
        (ErrorKind::Network, None) if error.message.contains("HTTP 403") => State::Unauthorized,
        (ErrorKind::Network, _) => State::Offline,
        (kind, _) => state::state_for(kind),
    }
}

/// Take away what is drawn. The slots stay: they are the embedder's.
fn clear(host: &Element, state: &Shared, reason: &'static str) {
    let (page, events) = {
        let mut inner = state.borrow_mut();
        inner.holding = false;
        inner.undrawn = None;
        (inner.page.take(), inner.events.clone())
    };
    end_hold(host);
    let Some(page) = page else { return };
    if !page.is_empty() {
        diagnostics::count(reason);
    }
    page.root.remove();
    if let Some(events) = events {
        events.dropped();
    }
}

/// Keep what is drawn until the entity it was pointed to is, unable to act:
/// it still shows the one before. Whether there is anything to keep.
fn hold(host: &Element, state: &Shared) -> bool {
    let mut inner = state.borrow_mut();
    let Some(page) = inner.page.as_ref().filter(|page| !page.is_empty()) else {
        return false;
    };
    let _ = page.root.set_attribute("inert", "");
    inner.holding = true;
    let _ = host.set_attribute(HOLDING, "");
    let _ = host.set_attribute("aria-busy", "true");
    true
}

fn end_hold(host: &Element) {
    let _ = host.remove_attribute(HOLDING);
    let _ = host.remove_attribute("aria-busy");
}

/// Give a hold up that is still on after [`HOLD_LIMIT_MS`].
fn limit_hold(host: &Element, state: &Shared) {
    let (host, state) = (host.clone(), state.clone());
    spawn_local(async move {
        let asked = state.borrow().asked;
        sleep(HOLD_LIMIT_MS).await;
        let still = {
            let inner = state.borrow();
            !inner.disposed && inner.holding && inner.asked == asked
        };
        if still {
            clear(&host, &state, names::DISPLAY_REMOVED_RESTART);
            state::set(&host, State::Loading);
        }
    });
}

/// The attribute carrying the chain of models rendered above an element.
///
/// A display stamps its own model onto the view it mounts, appended to
/// whatever its ancestors stamped. A nested display then reads the nearest
/// one to know what is already being rendered above it.
const MODEL_CHAIN: &str = "data-tonk-models";

/// The models being rendered above `host`, innermost last.
///
/// Looked up across shadow roots. `closest` stops at one, and a view that
/// renders inside an element's shadow tree (a notebook cell's results live
/// in `<tonk-prose>`'s) would otherwise start with an empty chain and never
/// see the notebook it sits in: a cell querying `notebook:` mounted the
/// notebook again in its own results, forever.
fn model_chain(host: &Element) -> Vec<String> {
    let selector = format!("[{MODEL_CHAIN}]");
    let mut at = host.clone();
    loop {
        if let Some(chain) = at
            .closest(&selector)
            .ok()
            .flatten()
            .and_then(|el| el.get_attribute(MODEL_CHAIN))
        {
            return chain.split('\u{1f}').map(str::to_owned).collect();
        }
        let root = at.get_root_node();
        match root.dyn_into::<web_sys::ShadowRoot>() {
            Ok(shadow) => at = shadow.host(),
            Err(_) => return Vec::new(),
        }
    }
}

/// Whether rendering `model` here would render it inside ITSELF.
///
/// Nesting is fine and common — a board of tiles, a workspace of sheets.
/// What is not fine is a model whose view mounts a display of the same
/// model, because that view mounts the same view again, forever. A notebook
/// whose cell queries `notebook:` is the case that found this: each result
/// card mounted a `<tonk-notebook>`, which bound editors, ran the cell, and
/// produced the results that mounted the next generation — ~200 queries a
/// second on an idle page, with the cards visibly flipping between the
/// nested notebook and a bare name as each frame replaced the last.
///
/// Only self-recursion is refused. A different model nested inside this one
/// is left alone however deep it goes — and so is the same model rendered
/// through a DIFFERENT facet: a directory template mounting a detail card
/// per instance of its own model is the canonical repeat pattern, not a
/// cycle. The hazard is re-entering the same (owner, facet) template —
/// notebook's `ui` mounting notebook's `ui` forever — so a chain entry
/// blocks only the facet it recorded. A bare entry with no facet (an
/// older stamp, or a test's hand-written chain) stays a blanket block.
///
/// When both sides name an ENTITY, it has to match too: what loops is the
/// same entity through the same view, and a notebook whose cell shows a
/// DIFFERENT notebook is a card, not a cycle. And an entity may appear
/// inside itself ONCE ([`SELF_NESTING`]): a notebook cell querying
/// `notebook:` shows its own notebook as a card, and only that card's own
/// repeat falls back to the default display. An entry or a display with
/// no entity (a directory) keeps the (owner, facet) rule and repeats
/// nothing.
fn renders_itself(host: &Element, model: &str, facet: &str, entity: Option<&str>) -> bool {
    let mut repeats = 0;
    for seen in model_chain(host) {
        let mut parts = seen.split('\u{1e}');
        let owner = parts.next().unwrap_or_default();
        let Some(seen_facet) = parts.next() else {
            if seen == model {
                return true;
            }
            continue;
        };
        if owner != model || seen_facet != facet {
            continue;
        }
        match (parts.next(), entity) {
            (Some(seen_entity), Some(entity)) if seen_entity != entity => {}
            (Some(_), Some(_)) => repeats += 1,
            _ => return true,
        }
    }
    repeats > SELF_NESTING
}

/// How many times an entity may be rendered inside itself through the
/// same view before the next repeat falls back to the default display.
const SELF_NESTING: usize = 1;

/// Record `(owner, facet)`, and the entity when the display has one, as
/// rendered, for the displays mounted inside `root`.
fn stamp_model_chain(
    host: &Element,
    root: &Element,
    model: &str,
    facet: &str,
    entity: Option<&str>,
) {
    let mut chain = model_chain(host);
    chain.push(match entity {
        Some(entity) => format!("{model}\u{1e}{facet}\u{1e}{entity}"),
        None => format!("{model}\u{1e}{facet}"),
    });
    let _ = root.set_attribute(MODEL_CHAIN, &chain.join("\u{1f}"));
}

fn dispatch_error(host: &Element, error: &ErrorDetail) {
    use serde::Serialize;
    // A plain object, and no `Map`, so a listener reads `event.detail.kind`.
    let plain = serde_wasm_bindgen::Serializer::json_compatible();
    let detail = error.serialize(&plain).unwrap_or(JsValue::NULL);
    dispatch(host, "tonk-display:error", &detail);
}

fn dispatch(host: &Element, name: &str, detail: &JsValue) {
    let init = CustomEventInit::new();
    init.set_detail(detail);
    init.set_bubbles(true);
    init.set_composed(true);
    if let Ok(event) = CustomEvent::new_with_event_init_dict(name, &init) {
        let _ = host.dispatch_event(&event);
    }
}

pub(crate) async fn sleep(ms: i32) {
    let promise = js_sys::Promise::new(&mut |resolve: Function, _| {
        if let Some(window) = window() {
            let _ = window.set_timeout_with_callback_and_timeout_and_arguments_0(&resolve, ms);
        }
    });
    let _ = JsFuture::from(promise).await;
}

#[cfg(all(test, target_arch = "wasm32", target_os = "unknown"))]
mod tests {
    use super::*;
    use serde_json::{Value as Json, json};
    use wasm_bindgen_test::wasm_bindgen_test_configure;
    use web_sys::{Document, HtmlInputElement, Node};

    wasm_bindgen_test_configure!(run_in_browser);

    /// A host that keeps what displays ask and send, and answers as told.
    struct Host {
        document: Document,
        /// `[element, view]` of each display that asked.
        asked: Array,
        /// `[event, answer]` of each event sent, `answer` settling it.
        sent: Array,
        /// How many streams were let go.
        ended: Array,
        /// `[key, events]` of each time what waits was left to be sent.
        left: Array,
        listeners: Vec<(&'static str, Closure<dyn Fn(CustomEvent)>)>,
        body: Element,
    }

    impl Host {
        fn new() -> Host {
            register();
            let document = window().unwrap().document().unwrap();
            let (asked, sent, ended) = (Array::new(), Array::new(), Array::new());
            let draw = {
                let (asked, ended) = (asked.clone(), ended.clone());
                Closure::<dyn Fn(CustomEvent)>::new(move |event: CustomEvent| {
                    event.prevent_default();
                    let detail = event.detail();
                    let view = Reflect::get(&detail, &"view".into()).unwrap();
                    asked.push(&Array::of2(&event.target().unwrap().into(), &view));
                    let ended = ended.clone();
                    let cancel = Closure::<dyn Fn()>::new(move || {
                        ended.push(&JsValue::TRUE);
                    });
                    let subscription = Object::new();
                    let cancel = cancel.into_js_value();
                    Reflect::set(&subscription, &"cancel".into(), &cancel).unwrap();
                    Reflect::set(&detail, &"subscription".into(), &subscription).unwrap();
                })
            };
            let fire = {
                let sent = sent.clone();
                Closure::<dyn Fn(CustomEvent)>::new(move |event: CustomEvent| {
                    event.prevent_default();
                    let detail = event.detail();
                    let fired = Reflect::get(&detail, &"event".into()).unwrap();
                    let result = js_sys::Promise::new(&mut |answer, lose| {
                        sent.push(&Array::of3(&fired, &answer, &lose));
                    });
                    Reflect::set(&detail, &"result".into(), &result).unwrap();
                })
            };
            let left = Array::new();
            let leave = {
                let left = left.clone();
                Closure::<dyn Fn(CustomEvent)>::new(move |event: CustomEvent| {
                    event.prevent_default();
                    let detail = event.detail();
                    let get = |name: &str| Reflect::get(&detail, &name.into()).unwrap();
                    left.push(&Array::of2(&get("key"), &get("events")));
                })
            };
            let listeners = vec![
                (tonk_host::events::LEAVE, leave),
                (tonk_host::events::DRAW, draw),
                (tonk_host::events::FIRE, fire),
            ];
            for (name, listener) in &listeners {
                document
                    .add_event_listener_with_callback(name, listener.as_ref().unchecked_ref())
                    .unwrap();
            }
            let body = document.create_element("div").unwrap();
            document.body().unwrap().append_child(&body).unwrap();
            Host {
                document,
                asked,
                sent,
                ended,
                left,
                listeners,
                body,
            }
        }

        async fn display(&self, markup: &str) -> Element {
            self.body.set_inner_html(markup);
            settle().await;
            self.body.first_element_child().unwrap()
        }

        fn asked(&self, at: u32) -> Json {
            plain(&Array::from(&self.asked.get(at)).get(1))
        }

        /// What waits as it was last left to be sent, and by which key.
        fn left(&self) -> (Json, Json) {
            let left = Array::from(&self.left.get(self.left.length() - 1));
            (plain(&left.get(0)), plain(&left.get(1)))
        }

        fn sent(&self, at: u32) -> Json {
            plain(&Array::from(&self.sent.get(at)).get(0))
        }

        async fn answer(&self, at: u32, status: u16, answer: Json) {
            let settled: Function = Array::from(&self.sent.get(at)).get(1).unchecked_into();
            let answered = json!({ "status": status, "answer": answer });
            settled.call1(&JsValue::NULL, &js(&answered)).unwrap();
            settle().await;
        }
    }

    impl Host {
        /// The connection breaks before the answer to the event `at` comes.
        async fn lose(&self, at: u32) {
            let lose: Function = Array::from(&self.sent.get(at)).get(2).unchecked_into();
            let error = js(&json!({ "kind": "network", "message": "broken" }));
            lose.call1(&JsValue::NULL, &error).unwrap();
            settle().await;
        }
    }

    impl Drop for Host {
        fn drop(&mut self) {
            self.body.remove();
            for (name, listener) in &self.listeners {
                let listener = listener.as_ref().unchecked_ref();
                let _ = self
                    .document
                    .remove_event_listener_with_callback(name, listener);
            }
        }
    }

    fn js(value: &Json) -> JsValue {
        js_sys::JSON::parse(&value.to_string()).unwrap()
    }

    fn plain(value: &JsValue) -> Json {
        let text = String::from(js_sys::JSON::stringify(value).unwrap());
        serde_json::from_str(&text).unwrap()
    }

    async fn settle() {
        sleep(20).await;
    }

    async fn draw(display: &Element, frame: Json) {
        call(display, "draw", &js(&frame), &json!({}));
        settle().await;
    }

    fn call(display: &Element, method: &str, payload: &JsValue, opts: &Json) {
        let method = Reflect::get(display, &method.into()).unwrap();
        let method: Function = method.unchecked_into();
        method.call2(display, payload, &js(opts)).unwrap();
    }

    fn element(id: u32, tag: &str, attributes: Json, events: Json) -> Json {
        json!({ "Create": { "id": id, "node": { "Element": {
            "tag": tag, "namespace": "Html", "attributes": attributes, "events": events,
        } } } })
    }

    fn text(id: u32, text: &str) -> Json {
        json!({ "Create": { "id": id, "node": { "Text": text } } })
    }

    fn place(id: u32, parent: Option<u32>) -> Json {
        json!({ "Place": { "id": id, "parent": parent, "before": null } })
    }

    fn begin(nonce: &str, ops: &[Json]) -> Json {
        let mut all = vec![json!({ "Begin": { "version": dialog_html::wire::VERSION } })];
        all.extend_from_slice(ops);
        json!({ "nonce": nonce, "from": 0, "ops": all })
    }

    /// `<p>says</p>`, whole.
    fn says(nonce: &str, says: &str) -> Json {
        let ops = [
            element(0, "p", json!([]), json!([])),
            text(1, says),
            place(1, Some(0)),
            place(0, None),
        ];
        begin(nonce, &ops)
    }

    fn state_of(display: &Element) -> String {
        display.get_attribute("data-state").unwrap_or_default()
    }

    fn shown(display: &Element) -> String {
        let root = display.query_selector(":scope > tonk-view").unwrap();
        root.map(|root| root.inner_html()).unwrap_or_default()
    }

    #[dialog_common::test]
    async fn it_asks_for_a_view_and_draws_what_comes() {
        let host = Host::new();
        let display = host
            .display("<tonk-display model=':app.todo/item' entity='todo:1'></tonk-display>")
            .await;
        assert_eq!(
            host.asked(0),
            json!({ "model": "app.todo/item", "view": "ui", "entity": "todo:1", "why": true, "wire": 5 })
        );
        assert_eq!(state_of(&display), "loading");
        assert!(!display.has_attribute("data-bound"));

        draw(&display, says("1", "one")).await;
        assert_eq!(shown(&display), "<p>one</p>");
        assert_eq!(state_of(&display), "ready");
        assert!(display.has_attribute("data-bound"));

        let changed = json!({ "Set": { "id": 1, "node": { "Text": "two" } } });
        draw(
            &display,
            json!({ "nonce": "1", "from": 5, "ops": [changed] }),
        )
        .await;
        assert_eq!(shown(&display), "<p>two</p>");
        display.remove();
        assert_eq!(host.ended.length(), 1);
    }

    /// A tab that goes to another page names its model and its relation one
    /// after another.
    #[dialog_common::test]
    async fn it_asks_once_for_what_changes_together() {
        let host = Host::new();
        let markup = "<tonk-display model='app/hub' relation='app.hub.view/ui' entity='tab:1'></tonk-display>";
        let display = host.display(markup).await;
        display.set_attribute("model", "app/board").unwrap();
        display
            .set_attribute("relation", "app.board.view/ui")
            .unwrap();
        settle().await;
        assert_eq!(host.asked.length(), 2, "first the hub, then the board");
        let asked = host.asked(1);
        assert_eq!(asked["model"], json!("app/board"));
        assert_eq!(asked["relation"], json!("app.board.view/ui"));
        draw(&display, says("1", "board")).await;
        assert_eq!(shown(&display), "<p>board</p>");
    }

    /// A concept without a directory of its own is listed all the same, under
    /// a notice that says so.
    #[dialog_common::test]
    async fn it_says_that_a_directory_is_no_view_of_the_concept() {
        let host = Host::new();
        let display = host
            .display("<tonk-display model='app.todo/item'></tonk-display>")
            .await;
        let mut listed = says("1", "all");
        listed["default"] = json!(true);
        draw(&display, listed).await;
        assert_eq!(state_of(&display), "default-view");
        let notice = display.query_selector("wa-callout").unwrap().unwrap();
        let said = "No `directory` view for app.todo/item; showing the default. \
             To give it one, write a `view/html` of `:todo-item-view/directory` after \
             `(concept :todo-item-view/directory :the app.todo.item.view/directory :as {:html any})`.";
        assert_eq!(notice.text_content().as_deref(), Some(said));
        assert_eq!(shown(&display), "<p>all</p>");

        draw(&display, says("2", "own")).await;
        assert_eq!(state_of(&display), "ready");
        assert!(display.query_selector("wa-callout").unwrap().is_none());
    }

    /// The worker reads the branch to say why nothing is drawn, and what the
    /// embedder says of it itself needs no such reason.
    #[dialog_common::test]
    async fn it_asks_for_no_reason_it_would_not_show() {
        let host = Host::new();
        host.display(
            "<tonk-display model='app.todo/item' entity='todo:1'>\
             <b slot='no-entity' hidden></b></tonk-display>",
        )
        .await;
        assert_eq!(host.asked(0).get("why"), None);
        host.display(
            "<tonk-display model='app.todo/item' entity='todo:1'>\
             <b slot='loading' hidden></b></tonk-display>",
        )
        .await;
        assert_eq!(host.asked(1)["why"], json!(true));
    }

    #[dialog_common::test]
    async fn it_shows_the_embedders_slot_while_there_is_no_row() {
        let host = Host::new();
        let display = host
            .display(
                "<tonk-display model='app.todo/item'>\
                 <b slot='empty' hidden>none yet</b></tonk-display>",
            )
            .await;
        assert_eq!(
            host.asked(0),
            json!({ "model": "app.todo/item", "view": "directory", "wire": 5 })
        );
        let slot = display.query_selector("b").unwrap().unwrap();
        draw(&display, begin("1", &[])).await;
        assert_eq!(state_of(&display), "empty");
        assert!(!slot.has_attribute("hidden"));

        let ops = [element(0, "p", json!([]), json!([])), place(0, None)];
        draw(&display, json!({ "nonce": "1", "from": 1, "ops": ops })).await;
        assert_eq!(state_of(&display), "ready");
        assert!(slot.has_attribute("hidden"));
        assert!(slot.is_connected());
    }

    /// The first element of a tag that a view draws gets the watch of the
    /// tag's definition beside it, which stays when the element goes.
    #[dialog_common::test]
    async fn it_shows_the_embedders_slot_once_the_last_row_is_gone() {
        let host = Host::new();
        let display = host
            .display(
                "<tonk-display model='app.todo/item'>\
                 <b slot='empty' hidden>none yet</b></tonk-display>",
            )
            .await;
        let slot = display.query_selector("b").unwrap().unwrap();
        let ops = [element(0, "p", json!([]), json!([])), place(0, None)];
        draw(&display, begin("1", &ops)).await;
        assert_eq!(state_of(&display), "ready");
        let watch = host.document.create_element("tonk-element-watch").unwrap();
        let root = display.query_selector(":scope > tonk-view").unwrap();
        root.unwrap().append_child(&watch).unwrap();

        let ops = [json!({ "Remove": { "id": 0, "dropped": [0] } })];
        draw(&display, json!({ "nonce": "1", "from": 3, "ops": ops })).await;
        assert_eq!(state_of(&display), "empty");
        assert!(!slot.has_attribute("hidden"));
        assert!(watch.is_connected());
    }

    /// An element that shows nothing of its own yet is a row all the same,
    /// with the watch of its definition beside it or without.
    #[dialog_common::test]
    async fn it_is_not_empty_while_it_draws_an_element_with_nothing_in_it() {
        let host = Host::new();
        let display = host
            .display(
                "<tonk-display model='app.todo/item'>\
                 <b slot='empty' hidden>none yet</b></tonk-display>",
            )
            .await;
        let ops = [element(0, "p", json!([]), json!([])), place(0, None)];
        draw(&display, begin("1", &ops)).await;
        assert_eq!(state_of(&display), "ready");
        let watch = host.document.create_element("tonk-element-watch").unwrap();
        let root = display.query_selector(":scope > tonk-view").unwrap();
        root.unwrap().append_child(&watch).unwrap();

        let set = json!({ "Set": { "id": 0, "node": { "Element": {
            "tag": "p", "namespace": "Html", "attributes": [["class", "wait"]], "events": [],
        } } } });
        draw(&display, json!({ "nonce": "1", "from": 3, "ops": [set] })).await;
        assert!(display.query_selector("p.wait").unwrap().is_some());
        assert_eq!(state_of(&display), "ready");
        let slot = display.query_selector("b").unwrap().unwrap();
        assert!(slot.has_attribute("hidden"));
    }

    #[dialog_common::test]
    async fn it_says_what_is_missing_and_draws_once_it_comes() {
        let host = Host::new();
        let markup = "<tonk-display model='app.todo/item' view='card'></tonk-display>";
        let display = host.display(markup).await;
        draw(&display, json!({ "absent": "model" })).await;
        assert_eq!(state_of(&display), "no-model");
        draw(&display, json!({ "absent": "view" })).await;
        assert_eq!(state_of(&display), "no-view");
        assert!(display.text_content().unwrap().contains("View not found"));
        draw(&display, says("1", "one")).await;
        assert_eq!(state_of(&display), "ready");
        assert_eq!(display.text_content().unwrap(), "one");
        let said = json!({ "refused": [{ "severity": "error", "message": "no such part" }] });
        draw(&display, said).await;
        assert_eq!(state_of(&display), "malformed");
        assert!(display.text_content().unwrap().contains("no such part"));
    }

    /// An entity that no view draws is shown as what is said of it: in place of
    /// a view that isn't there, or with what keeps the view from drawing it.
    #[dialog_common::test]
    async fn it_shows_the_facts_of_what_is_not_drawn() {
        let host = Host::new();
        let markup = "<tonk-display model='app.todo/item' entity='todo:1'></tonk-display>";
        let display = host.display(markup).await;
        let said = || {
            let callout = display.query_selector("wa-callout").unwrap();
            let callout = callout.map(|callout| callout.text_content().unwrap());
            let notation = display.query_selector("tonk-notation").unwrap();
            let line = notation.as_ref().map(|shown| {
                let script = shown.query_selector("script").unwrap().unwrap();
                (
                    script.text_content().unwrap(),
                    shown.get_attribute("data-error-1"),
                )
            });
            (callout.unwrap_or_default(), line)
        };
        let milk = "(todo:1 :todo/title \"Milk\")\n(todo:1 :todo/size 3)";
        let facts = json!({ "text": milk, "lacks": [] });
        draw(&display, json!({ "absent": "view", "facts": facts })).await;
        assert_eq!(state_of(&display), "default-view");
        let notice = "No `ui` view for app.todo/item; showing the default. \
             To give it one, write a `view/html` of `:todo-item-view/ui` after \
             `(concept :todo-item-view/ui :the app.todo.item.view/ui :as {:html any})`.";
        assert_eq!(said(), (notice.to_owned(), Some((milk.to_owned(), None))));

        let undrawn = |text: &str, whys: &[(u32, &str)]| {
            let lacks = whys
                .iter()
                .map(|(line, why)| json!({ "line": line, "why": why }));
            let lacks: Vec<Json> = lacks.collect();
            json!({ "undrawn": { "text": text, "lacks": lacks } })
        };
        draw(&display, begin("1", &[])).await;
        assert_eq!(said().0, "Not found");
        let why = "nothing says `:todo/size` of it";
        let lacking = "(todo:1 :todo/title \"Milk\")\n(todo:1 :todo/size _)";
        draw(&display, undrawn(lacking, &[(1, why)])).await;
        assert_eq!(state_of(&display), "no-entity");
        let missing = "Concept mismatch: a required fact is missing";
        let shown = Some((lacking.to_owned(), Some(why.to_owned())));
        assert_eq!(said(), (missing.to_owned(), shown));
        // Operations that still draw nothing leave it.
        draw(&display, json!({ "nonce": "1", "from": 1, "ops": [] })).await;
        assert_eq!(said().0, missing);

        draw(&display, undrawn(milk, &[(1, "`3` is no text")])).await;
        assert_eq!(said().0, "Concept mismatch: a value is of another type");
        draw(&display, undrawn(milk, &[])).await;
        assert_eq!(said().0, "The view draws nothing for this");
        draw(&display, undrawn("(todo:1 :todo/title _)", &[(0, why)])).await;
        assert_eq!(said().0, "Not found");
        draw(&display, says("2", "one")).await;
        assert_eq!(state_of(&display), "ready");
        assert_eq!(said(), (String::new(), None));
    }

    fn input(nonce: &str) -> Json {
        let bound = json!([{
            "binding": 7, "kind": "input", "reads": [{ "Current": "Value" }],
            "command": "rename", "posts": true, "prevent_default": false, "stop_propagation": false,
        }]);
        let mut held = element(0, "input", json!([["value", "held"]]), bound);
        held["Create"]["row"] = json!("the todo");
        begin(nonce, &[held, place(0, None)])
    }

    fn type_in(display: &Element, text: &str) -> HtmlInputElement {
        let input = display.query_selector("input").unwrap().unwrap();
        let input: HtmlInputElement = input.unchecked_into();
        let _ = input.focus();
        input.set_value(text);
        let event = web_sys::Event::new("input").unwrap();
        input.dispatch_event(&event).unwrap();
        input
    }

    #[dialog_common::test]
    async fn it_sends_events_one_at_a_time() {
        let host = Host::new();
        let markup = "<tonk-display model='app.todo/item' entity='todo:1'></tonk-display>";
        let display = host.display(markup).await;
        draw(&display, input("1")).await;

        type_in(&display, "one");
        type_in(&display, "two");
        settle().await;
        assert_eq!(host.sent.length(), 1, "the second waits for the first");
        assert_eq!(
            host.sent(0),
            json!({ "id": host.sent(0)["id"], "nonce": "1", "after": 3, "asked": host.asked(0),
                    "fired": { "binding": 7, "data": [{ "Text": "one" }], "command": "rename" } })
        );

        // Answered, and what it wrote is not here yet.
        host.answer(0, 200, json!({ "nonce": "1", "upto": 4 }))
            .await;
        assert_eq!(host.sent.length(), 1, "the page isn't there yet");
        let held = json!({ "Set": { "id": 0, "node": { "Element": {
            "tag": "input", "namespace": "Html", "attributes": [["value", "one"]], "events": [{
                "binding": 7, "kind": "input", "reads": [{ "Current": "Value" }],
                "command": "rename", "posts": true, "prevent_default": false, "stop_propagation": false,
            }],
        } } } });
        draw(&display, json!({ "nonce": "1", "from": 3, "ops": [held] })).await;
        assert_eq!(host.sent.length(), 2);
        assert_eq!(host.sent(1)["after"], json!(4));
    }

    /// A refused event leaves the text the person typed, marked, whatever the
    /// data says by then. The next goes from there, and takes its place.
    #[dialog_common::test]
    async fn it_keeps_the_text_of_a_refused_event() {
        let host = Host::new();
        let markup = "<tonk-display model='app.todo/item' entity='todo:1'></tonk-display>";
        let display = host.display(markup).await;
        draw(&display, input("1")).await;
        let typed = type_in(&display, "mine");
        settle().await;
        let refused = json!({ "refused": "the row changed", "nonce": "1", "upto": 4 });
        host.answer(0, 409, refused).await;
        assert_eq!(typed.value(), "mine");
        let Json::Array(ops) = input("1")["ops"].take() else {
            unreachable!()
        };
        let node = ops[1]["Create"]["node"].clone();
        let back = json!({ "Set": { "id": 0, "node": node } });
        draw(&display, json!({ "nonce": "1", "from": 3, "ops": [back] })).await;
        assert_eq!(typed.value(), "mine");
        assert!(typed.has_attribute("data-unsaved"));
        let said = display.get_attribute(REFUSED);
        assert_eq!(said.as_deref(), Some("This was not saved: the row changed"));
        assert_eq!(state_of(&display), "ready");
        assert_eq!(host.asked.length(), 1, "nothing is drawn again");
        type_in(&display, "again");
        settle().await;
        assert!(!typed.has_attribute("data-unsaved") && !display.has_attribute(REFUSED));
        assert_eq!(host.sent(1)["after"], json!(4));
    }

    /// A form that closes on a save waits for it. Refused, it stays open with
    /// its text, says so where it is seen, and is sent again; saved, it closes
    /// and is emptied, unless more was typed since.
    #[dialog_common::test]
    async fn it_closes_a_form_once_it_is_saved() {
        let host = Host::new();
        let display = host
            .display("<tonk-display model='app.todo/list'></tonk-display>")
            .await;
        let bound = json!([{
            "binding": 3, "kind": "submit", "reads": [{ "Control": "title" }],
            "posts": true, "prevent_default": true, "stop_propagation": false,
        }]);
        let radio = json!([["type", "radio"], ["name", "open"], ["id", "none"]]);
        let form = json!([["data-close-radio", "none"], ["data-close-dialog", ""]]);
        let ops = [
            element(0, "input", radio, json!([])),
            place(0, None),
            element(1, "wa-dialog", json!([]), json!([])),
            element(2, "form", form, bound),
            element(3, "input", json!([["name", "title"]]), json!([])),
            place(3, Some(2)),
            place(2, Some(1)),
            place(1, None),
        ];
        draw(&display, begin("1", &ops)).await;
        let at = |selector: &str| display.query_selector(selector).unwrap().unwrap();
        let (form, dialog) = (at("form"), at("wa-dialog"));
        let title: HtmlInputElement = at("[name=title]").unchecked_into();
        let radio: HtmlInputElement = at("#none").unchecked_into();
        let open = |open: bool| {
            Reflect::set(&dialog, &"open".into(), &open.into()).unwrap();
            radio.set_checked(!open);
        };
        let is_open = || {
            let open = Reflect::get(&dialog, &"open".into()).unwrap().is_truthy();
            assert_eq!(open, !radio.checked());
            open
        };
        let submit = || {
            let init = web_sys::EventInit::new();
            init.set_cancelable(true);
            let event = web_sys::Event::new_with_event_init_dict("submit", &init).unwrap();
            form.dispatch_event(&event).unwrap();
        };
        open(true);
        title.set_value("mine");
        submit();
        submit();
        settle().await;
        assert!(is_open(), "nothing says yet that it is saved");
        let refused = json!({ "refused": "no", "nonce": "1", "upto": 9 });
        host.answer(0, 409, refused).await;
        assert_eq!(host.sent.length(), 1, "the second was the same");
        assert!(is_open());
        assert_eq!(title.value(), "mine");
        assert!(title.has_attribute("data-unsaved"));
        let said = form.get_attribute(REFUSED);
        assert_eq!(said.as_deref(), Some("This was not saved: no"));
        assert!(!display.has_attribute(REFUSED));

        submit();
        settle().await;
        assert!(!form.has_attribute(REFUSED));
        title.set_value("mine and more");
        host.answer(1, 200, json!({ "nonce": "1", "upto": 9 }))
            .await;
        assert!(is_open(), "that isn't saved");

        submit();
        settle().await;
        host.answer(2, 200, json!({ "nonce": "1", "upto": 9 }))
            .await;
        assert!(!is_open());
        assert_eq!(title.value(), "");
    }

    /// An element that acts as it is put in, as `<page-mount>` does, sends
    /// its event once the operations that brought it are applied.
    #[dialog_common::test]
    async fn it_sends_what_is_fired_while_it_draws() {
        let host = Host::new();
        let define = Function::new_no_args(
            "customElements.get('test-acts') || customElements.define('test-acts', \
             class extends HTMLElement { connectedCallback() { \
             this.dispatchEvent(new CustomEvent('mount')); } });",
        );
        define.call0(&JsValue::NULL).unwrap();
        let display = host
            .display("<tonk-display model='app.todo/list'></tonk-display>")
            .await;
        draw(&display, begin("1", &[])).await;
        let bound = json!([{
            "binding": 3, "kind": "mount", "reads": [],
            "posts": true, "prevent_default": false, "stop_propagation": false,
        }]);
        let ops = [element(0, "test-acts", json!([]), bound), place(0, None)];
        draw(&display, json!({ "nonce": "1", "from": 1, "ops": ops })).await;
        let fired = json!({ "id": host.sent(0)["id"], "nonce": "1", "after": 3, "asked": host.asked(0),
                            "fired": { "binding": 3, "data": [] } });
        assert_eq!(host.sent(0), fired);
        assert_eq!(host.sent.length(), 1);
    }

    /// The worker starts over with a new telling: events go by it, once the one
    /// that was on its way is answered.
    #[dialog_common::test]
    async fn it_goes_by_the_new_telling_once_the_worker_starts_over() {
        let host = Host::new();
        let markup = "<tonk-display model='app.todo/item' entity='todo:1'></tonk-display>";
        let display = host.display(markup).await;
        draw(&display, input("1")).await;
        let root = display.query_selector("tonk-view").unwrap().unwrap();
        type_in(&display, "one");
        settle().await;
        draw(&display, input("2")).await;
        assert!(root.is_connected(), "the same view stays where it is");
        type_in(&display, "two");
        settle().await;
        assert_eq!(host.sent.length(), 1, "nothing says yet if it was taken");
        host.answer(0, 200, json!({ "nonce": "2", "upto": 3 }))
            .await;
        assert_eq!(host.sent.length(), 2);
        assert_eq!(host.sent(1)["nonce"], json!("2"));
        assert_eq!(host.sent(1)["after"], json!(3));
    }

    #[dialog_common::test]
    async fn it_asks_again_where_the_worker_keeps_the_view_no_more() {
        let host = Host::new();
        let markup = "<tonk-display model='app.todo/item' entity='todo:1'></tonk-display>";
        let display = host.display(markup).await;
        draw(&display, input("1")).await;
        type_in(&display, "one");
        settle().await;
        host.answer(0, 404, json!("no such view")).await;
        assert_eq!(host.asked.length(), 2);
        assert_eq!(host.sent.length(), 1, "not before it is drawn again");

        // Nothing was done, so it goes once more, as what it was fired as.
        draw(&display, input("2")).await;
        assert_eq!(host.sent.length(), 2);
        assert_eq!(host.sent(1)["nonce"], json!("2"));
        assert_eq!(host.sent(1)["waited"], json!(true));
        assert_eq!(host.sent(1)["fired"], host.sent(0)["fired"]);
        // And then no more.
        host.answer(1, 404, json!("no such view")).await;
        assert_eq!(host.asked.length(), 3);
        let input = draw_again(&display).await;
        assert_eq!(host.sent.length(), 2);
        assert_eq!(
            display.get_attribute(REFUSED).unwrap(),
            "This was not saved."
        );
        assert_eq!(input.value(), "one", "the person's text");
        assert!(input.has_attribute("data-unsaved"));

        // And where what came does not follow what is here.
        draw(&display, json!({ "nonce": "3", "from": 9, "ops": [] })).await;
        assert_eq!(host.asked.length(), 4);
        assert_eq!(host.ended.length(), 3);
        assert!(display.query_selector("input").unwrap().is_some());
    }

    async fn draw_again(display: &Element) -> HtmlInputElement {
        draw(display, input("3")).await;
        let input = display.query_selector("input").unwrap().unwrap();
        input.unchecked_into()
    }

    /// A button that says nothing the person entered.
    fn button(nonce: &str) -> Json {
        let bound = json!([{
            "binding": 4, "kind": "click", "reads": ["Time"], "command": "move up",
            "posts": true, "prevent_default": false, "stop_propagation": false,
        }]);
        let held = element(0, "button", json!([]), bound);
        begin(nonce, &[held, place(0, None)])
    }

    async fn press(display: &Element) {
        let button = display.query_selector("button").unwrap().unwrap();
        let button: HtmlElement = button.unchecked_into();
        button.click();
        settle().await;
    }

    /// An edit that waited while the worker started over says so, since its
    /// binding's number is another's by then, and what it posts.
    #[dialog_common::test]
    async fn it_sends_what_waited_as_what_it_was_fired_as() {
        let host = Host::new();
        let markup = "<tonk-display model='app.todo/item' entity='todo:1'></tonk-display>";
        let display = host.display(markup).await;
        draw(&display, input("1")).await;
        type_in(&display, "one");
        type_in(&display, "two");
        settle().await;
        draw(&display, input("2")).await;
        host.answer(0, 200, json!({ "nonce": "2", "upto": 3 }))
            .await;
        assert_eq!(host.sent.length(), 2);
        let waited = host.sent(1);
        assert_eq!(
            (&waited["nonce"], &waited["waited"]),
            (&json!("2"), &json!(true))
        );
        assert_eq!(waited["fired"]["command"], json!("rename"));
        assert_eq!(waited["fired"]["data"], json!([{ "Text": "two" }]));
    }

    /// Nothing is sent to a worker that said it keeps the view no more, until it
    /// draws it again. Then each goes, in the order they were made.
    #[dialog_common::test]
    async fn it_sends_nothing_until_the_view_is_drawn_again() {
        let host = Host::new();
        let markup = "<tonk-display model='app.todo/item' entity='todo:1'></tonk-display>";
        let display = host.display(markup).await;
        draw(&display, input("1")).await;
        type_in(&display, "one");
        settle().await;
        host.answer(0, 404, json!("no such view")).await;
        type_in(&display, "two");
        settle().await;
        assert_eq!(host.sent.length(), 1);
        draw(&display, input("2")).await;
        host.answer(1, 200, json!({ "nonce": "2", "upto": 3 }))
            .await;
        let texts = [host.sent(1), host.sent(2)].map(|sent| sent["fired"]["data"][0].clone());
        assert_eq!(texts, [json!({ "Text": "one" }), json!({ "Text": "two" })]);
        assert_eq!(host.sent.length(), 3);
    }

    /// A worker that started over may not have back yet where the tab is, and
    /// draws nothing of it at first. What waits is sent once it draws the view:
    /// a view that draws nothing would refuse all of it.
    #[dialog_common::test]
    async fn it_sends_what_waited_once_the_view_draws_something() {
        let host = Host::new();
        let markup = "<tonk-display model='app.todo/item' entity='todo:1'></tonk-display>";
        let display = host.display(markup).await;
        draw(&display, input("1")).await;
        let typed = type_in(&display, "one");
        settle().await;
        host.answer(0, 404, json!("no such view")).await;
        assert_eq!(host.asked.length(), 2);
        draw(&display, begin("2", &[])).await;
        let why = json!({ "undrawn": { "text": "(todo:1 :todo/title _)", "lacks": [] } });
        draw(&display, why).await;
        assert_eq!(host.sent.length(), 1, "nothing drawn takes it");
        assert!(typed.is_connected());
        assert_eq!(typed.value(), "one");
        draw(&display, input("3")).await;
        assert_eq!(host.sent.length(), 2);
        assert_eq!(host.sent(1)["nonce"], json!("3"));
        assert_eq!(host.sent(1)["fired"]["data"], json!([{ "Text": "one" }]));
        assert!(!display.has_attribute(REFUSED));
    }

    /// What is gone for good is no longer shown once the wait is over, and why
    /// it isn't drawn is said then.
    #[dialog_common::test]
    async fn it_shows_that_nothing_is_there_once_the_wait_is_over() {
        let host = Host::new();
        let markup = "<tonk-display model='app.todo/item' entity='todo:1'></tonk-display>";
        let display = host.display(markup).await;
        draw(&display, input("1")).await;
        type_in(&display, "one");
        settle().await;
        host.answer(0, 404, json!("no such view")).await;
        draw(&display, begin("2", &[])).await;
        let text = "(todo:1 :todo/title _)";
        draw(
            &display,
            json!({ "undrawn": { "text": text, "lacks": [] } }),
        )
        .await;
        assert_eq!(state_of(&display), "ready");
        sleep(RECONNECT_GRACE_MS + 200).await;
        assert!(display.query_selector("input").unwrap().is_none());
        assert_eq!(state_of(&display), "no-entity");
        assert!(display.text_content().unwrap_or_default().contains(text));
        assert_eq!(host.sent.length(), 2, "it is told that it isn't saved");
    }

    /// No answer says whether it was done: the text stays and is marked, the
    /// display says so until the person does more, and it isn't sent again.
    /// What says nothing the person entered goes without what it posts then,
    /// until the page shows another telling.
    #[dialog_common::test]
    async fn it_says_what_may_not_have_been_saved() {
        let host = Host::new();
        let lost = "<tonk-display model='app.todo/item' entity='todo:2'></tonk-display>";
        let display = host.display(lost).await;
        draw(&display, input("1")).await;
        let typed = type_in(&display, "mine");
        settle().await;
        host.lose(0).await;
        // The next worker's telling has the old text: it stays marked, and the
        // event isn't sent again.
        draw(&display, input("2")).await;
        let said = display.get_attribute(REFUSED);
        assert_eq!(said.as_deref(), Some("This may not have been saved."));
        assert!(typed.is_connected() && typed.has_attribute("data-unsaved"));
        assert_eq!(typed.value(), "mine");
        assert_eq!(host.sent.length(), 1, "it may have been done");
        drop(host);

        let host = Host::new();
        let markup = "<tonk-display model='app.todo/item' entity='todo:1'></tonk-display>";
        let display = host.display(markup).await;
        draw(&display, input("1")).await;
        let typed = type_in(&display, "mine");
        settle().await;
        assert!(!display.has_attribute(REFUSED));
        host.answer(0, 500, json!("stopped")).await;
        let said = display.get_attribute(REFUSED);
        assert_eq!(said.as_deref(), Some("This may not have been saved."));
        assert_eq!(typed.value(), "mine");
        assert!(typed.has_attribute("data-unsaved"));
        assert_eq!(host.sent.length(), 1);
        type_in(&display, "again");
        assert!(!display.has_attribute(REFUSED));

        let display = host.display(markup).await;
        draw(&display, button("1")).await;
        press(&display).await;
        assert_eq!(host.sent(2)["fired"]["command"], json!("move up"));
        host.answer(2, 500, json!("stopped")).await;
        press(&display).await;
        assert_eq!(host.sent(3)["fired"].get("command"), None);
        assert_eq!(host.sent(3).get("waited"), None);
        host.answer(3, 409, json!({ "refused": "no", "nonce": "2", "upto": 3 }))
            .await;
        draw(&display, button("2")).await;
        press(&display).await;
        assert_eq!(host.sent(4)["fired"]["command"], json!("move up"));
    }

    /// What still waits is sent at once as the display goes, for the branch
    /// it was of: the worker keeps the view until then.
    #[dialog_common::test]
    async fn it_sends_what_waits_as_it_goes() {
        let markup = "<tonk-display model='app.todo/item' entity='todo:1' with='main@did:key:z6Mk'></tonk-display>";
        let host = Host::new();
        let display = host.display(markup).await;
        draw(&display, input("1")).await;
        for text in ["one", "two", "three"] {
            type_in(&display, text);
        }
        settle().await;
        assert_eq!(host.sent.length(), 1);
        assert_eq!(texts(&host.left().1), ["one", "two", "three"]);
        display.remove();
        settle().await;
        let sent: Vec<_> = (0..host.sent.length()).map(|at| host.sent(at)).collect();
        assert_eq!(texts(&json!(sent)), ["one", "two", "three"]);
        // A page above may go before it has sent them on: they are left until
        // they are answered, each as it was sent, which the worker takes once.
        assert_eq!(host.left().1, json!(sent));
        host.answer(0, 200, json!({ "nonce": "1", "upto": 3 }))
            .await;
        assert_eq!(host.ended.length(), 0, "kept until they are answered");
        host.answer(1, 200, json!({ "nonce": "1", "upto": 4 }))
            .await;
        host.answer(2, 200, json!({ "nonce": "1", "upto": 5 }))
            .await;
        assert_eq!(host.ended.length(), 1);
        assert_eq!(host.left().1, json!([]));
    }

    /// A page that is closed sends nothing itself, so what waits is left with
    /// whoever does, as of where the page is, and taken back as it is answered.
    #[dialog_common::test]
    async fn it_leaves_what_waits_to_be_sent_should_the_page_close() {
        let host = Host::new();
        let markup = "<tonk-display model='app.todo/item' entity='todo:1'></tonk-display>";
        let display = host.display(markup).await;
        draw(&display, input("1")).await;
        type_in(&display, "one");
        settle().await;
        assert_eq!(host.left().1, json!([host.sent(0)]));
        for text in ["two", "three"] {
            type_in(&display, text);
        }
        settle().await;
        let (key, left) = host.left();
        assert_eq!(texts(&left), ["one", "two", "three"]);
        let left = left.as_array().unwrap();
        let place = |event: &Json| (event["nonce"].clone(), event["after"].clone());
        let sent = place(&host.sent(0));
        assert_eq!(place(&left[1]), sent);
        let ids = left.iter().map(|event| event["id"].as_str().unwrap());
        assert_eq!(ids.collect::<std::collections::HashSet<_>>().len(), 3);
        host.answer(0, 200, json!({ "nonce": "1", "upto": sent.1 }))
            .await;
        assert_eq!(host.sent.length(), 2);
        assert_eq!(
            (host.left().0, texts(&host.left().1)),
            (key, vec!["two".to_owned(), "three".to_owned()])
        );
        host.answer(1, 200, json!({ "nonce": "1", "upto": sent.1 }))
            .await;
        assert_eq!(texts(&host.left().1), ["three"]);
        host.answer(2, 200, json!({ "nonce": "1", "upto": sent.1 }))
            .await;
        assert_eq!(host.left().1, json!([]));
    }

    /// What a sealed page is told of where it is, until this is dropped.
    struct At(JsValue);

    impl At {
        fn new(with: &str, path: &str) -> At {
            let window = window().unwrap();
            let before = Reflect::get(&window, &"tonk".into()).unwrap();
            let at = At(before);
            at.moves(with, path);
            at
        }

        fn moves(&self, with: &str, path: &str) {
            let context = json!({ "with": with, "site": "site:1", "route": path });
            let tonk = js(&json!({ "context": context }));
            Reflect::set(&window().unwrap(), &"tonk".into(), &tonk).unwrap();
        }
    }

    impl Drop for At {
        fn drop(&mut self) {
            Reflect::set(&window().unwrap(), &"tonk".into(), &self.0).unwrap();
        }
    }

    /// The worker may be stopped, and the page gone before another draws it
    /// anything: an event says what draws its view, and where the tab was.
    #[dialog_common::test]
    async fn it_says_with_an_event_what_draws_its_view() {
        let at = At::new("main@did:key:zSpace", "/board");
        let host = Host::new();
        let markup = "<tonk-display model='app.todo/item' entity='todo:1'></tonk-display>";
        let display = host.display(markup).await;
        draw(&display, input("1")).await;
        for text in ["one", "two"] {
            type_in(&display, text);
        }
        settle().await;
        let asked = host.asked(0);
        let tab = |path: &str| json!({ "site": "site:1", "path": path });
        for event in [host.sent(0), host.left().1[0].clone()] {
            assert_eq!((&event["asked"], &event["tab"]), (&asked, &tab("/board")));
        }
        // The tab goes on, and the view with it.
        at.moves("main@did:key:zSpace", "/other");
        draw(&display, json!({ "nonce": "1", "from": 3, "ops": [] })).await;
        type_in(&display, "three");
        settle().await;
        // Each is of where the tab was as it was done.
        let tabs = host.left().1.as_array().unwrap().clone();
        let tabs: Vec<_> = tabs.iter().map(|event| event["tab"].clone()).collect();
        assert_eq!(tabs, [tab("/board"), tab("/board"), tab("/other")]);
    }

    /// What it shows of another space does not depend on the tab's page.
    #[dialog_common::test]
    async fn it_says_no_tab_of_what_another_space_holds() {
        let _at = At::new("main@did:key:zSpace", "/board");
        let host = Host::new();
        for (with, tab) in [("did:key:zSpace", true), ("main@did:key:zOther", false)] {
            let markup = format!(
                "<tonk-display with='{with}' model='app.todo/item' entity='todo:1'></tonk-display>"
            );
            let display = host.display(&markup).await;
            draw(&display, input("1")).await;
            let sent = host.sent.length();
            type_in(&display, "one");
            settle().await;
            assert_eq!(host.sent(sent).get("tab").is_some(), tab, "{with}");
        }
    }

    /// A worker that kept no view took the event all the same. The view is
    /// asked for again, and what waits goes by what is drawn then.
    #[dialog_common::test]
    async fn it_asks_again_after_an_event_the_view_was_drawn_for_alone() {
        let host = Host::new();
        let markup = "<tonk-display model='app.todo/item' entity='todo:1'></tonk-display>";
        let display = host.display(markup).await;
        draw(&display, input("1")).await;
        for text in ["one", "two"] {
            type_in(&display, text);
        }
        settle().await;
        let after = host.sent(0)["after"].clone();
        let taken = json!({ "nonce": "1", "upto": after, "saved": true, "gone": true });
        host.answer(0, 200, taken).await;
        assert!(!display.has_attribute(REFUSED));
        assert_eq!(host.asked.length(), 2);
        assert_eq!(host.sent.length(), 1, "nothing goes by what is gone");
        assert_eq!(texts(&host.left().1), ["two"]);
        draw(&display, input("2")).await;
        assert_eq!(host.sent.length(), 2);
        let sent = host.sent(1);
        assert_eq!(
            (&sent["nonce"], &sent["waited"]),
            (&json!("2"), &json!(true))
        );
        assert_eq!(texts(&json!([sent])), ["two"]);
    }

    /// A tab that goes on to another page of the app keeps its display: what
    /// waited is of the view it was done in, not of the next.
    #[dialog_common::test]
    async fn it_sends_what_waits_before_it_shows_something_else() {
        for (name, value) in [("model", "app.todo/other"), ("entity", "todo:2")] {
            let host = Host::new();
            let markup = "<tonk-display model='app.todo/item' entity='todo:1'></tonk-display>";
            let display = host.display(markup).await;
            draw(&display, input("1")).await;
            for text in ["one", "two", "three"] {
                type_in(&display, text);
            }
            settle().await;
            assert_eq!(host.sent.length(), 1);
            display.set_attribute(name, value).unwrap();
            settle().await;
            assert_eq!(host.sent.length(), 3, "{name}");
            let sent = json!([host.sent(1), host.sent(2)]);
            assert_eq!(texts(&sent), ["two", "three"]);
            for event in sent.as_array().unwrap() {
                assert_eq!(event["asked"], host.asked(0));
                assert_eq!(event["nonce"], "1");
            }
            let sent: Vec<_> = (0..3).map(|at| host.sent(at)).collect();
            assert_eq!(host.left().1, json!(sent), "left until answered");
            draw(&display, input("2")).await;
            host.answer(0, 200, json!({ "nonce": "1", "upto": 3, "saved": true }))
                .await;
            assert_eq!(host.sent.length(), 3, "nothing goes by the next view");
            assert_eq!(host.left().1, json!(sent), "two aren't answered");
            for at in [1, 2] {
                let answer = json!({ "nonce": "1", "upto": 3, "saved": true });
                host.answer(at, 200, answer).await;
            }
            assert_eq!(host.left().1, json!([]));
        }
    }

    /// An event that came back waits again, and goes with the page if that
    /// goes now.
    #[dialog_common::test]
    async fn it_leaves_an_event_that_came_back() {
        let host = Host::new();
        let markup = "<tonk-display model='app.todo/item' entity='todo:1'></tonk-display>";
        let display = host.display(markup).await;
        draw(&display, input("1")).await;
        type_in(&display, "one");
        settle().await;
        host.answer(0, 404, json!("no such view")).await;
        assert_eq!(texts(&host.left().1), ["one"]);
        // The worker took the page for gone, as it was long in asking again.
        let id = &host.sent(0)["id"];
        let early = json!({ "control": "unsaved", "reason": "This was not saved", "event": id });
        call(&display, "notice", &js(&early), &json!({}));
        assert!(!display.has_attribute(REFUSED));
        draw(&display, input("2")).await;
        assert_eq!(host.sent(1)["id"], host.sent(0)["id"]);
        assert_eq!(host.left().1, json!([host.sent(1)]));
        // It is let go the second time, and the page says so.
        host.answer(1, 404, json!("no such view")).await;
        assert!(display.has_attribute(REFUSED));
        assert_eq!(host.left().1, json!([]), "what was refused isn't left");
    }

    /// What another page left was refused when nobody was there to be told.
    #[dialog_common::test]
    async fn it_says_what_an_earlier_page_did_not_save() {
        let host = Host::new();
        let markup = "<tonk-display model='app.todo/item' entity='todo:1'></tonk-display>";
        let display = host.display(markup).await;
        draw(&display, input("1")).await;
        let said = "This was not saved: “Oats”";
        let notice = json!({ "control": "unsaved", "reason": said });
        call(&display, "notice", &js(&notice), &json!({}));
        assert_eq!(display.get_attribute(REFUSED).as_deref(), Some(said));
        let other = json!({ "control": "unsaved", "reason": "Another" });
        for notice in [&other, &notice] {
            call(&display, "notice", &js(notice), &json!({}));
        }
        let both = format!("{said}\nAnother");
        assert_eq!(display.get_attribute(REFUSED), Some(both));
        assert_eq!(state_of(&display), "ready");
        type_in(&display, "mine");
        settle().await;
        assert!(!display.has_attribute(REFUSED));
    }

    fn texts(events: &Json) -> Vec<String> {
        let events = events.as_array().unwrap().iter();
        let text = |event: &Json| {
            event["fired"]["data"][0]["Text"]
                .as_str()
                .map(str::to_owned)
        };
        events.map(|event| text(event).unwrap()).collect()
    }

    #[dialog_common::test]
    async fn it_gives_a_display_it_draws_the_branch_it_is_of() {
        let host = Host::new();
        let display = host
            .display("<tonk-display model='app.todo/list' with='main@did:key:z6Mk'></tonk-display>")
            .await;
        let nested = |id, with: Json| {
            let mut attributes = vec![json!(["model", "app.todo/item"])];
            if with != json!([]) {
                attributes.push(with);
            }
            element(id, "tonk-display", json!(attributes), json!([]))
        };
        let ops = [
            nested(0, json!([])),
            place(0, None),
            nested(1, json!(["with", "main@profile:tonk"])),
            place(1, None),
        ];
        draw(&display, begin("1", &ops)).await;
        let drawn = display
            .query_selector_all("tonk-view > tonk-display")
            .unwrap();
        let with = |at| {
            let node: Node = drawn.item(at).unwrap();
            node.unchecked_into::<Element>().get_attribute("with")
        };
        assert_eq!(with(0).as_deref(), Some("main@did:key:z6Mk"));
        assert_eq!(with(1).as_deref(), Some("main@profile:tonk"));
        assert_eq!(host.asked.length(), 3, "each asks once, once it stands");
    }

    #[dialog_common::test]
    async fn it_draws_no_view_inside_itself_forever() {
        let host = Host::new();
        let markup = "<tonk-display model='app.todo/item' entity='todo:1'></tonk-display>";
        let mut display = host.display(markup).await;
        for _ in 0..2 {
            let within = json!([["model", "app.todo/item"], ["entity", "todo:1"]]);
            let ops = [
                element(0, "tonk-display", within, json!([])),
                place(0, None),
            ];
            draw(&display, begin("1", &ops)).await;
            let inner = display.query_selector("tonk-display").unwrap();
            display = inner.unwrap();
        }
        assert_eq!(host.asked.length(), 2, "itself once, and no more");
        assert_eq!(state_of(&display), "no-view");
    }

    #[dialog_common::test]
    async fn it_keeps_what_it_shows_through_a_reconnect_and_to_another_entity() {
        let host = Host::new();
        let markup = "<tonk-display model='app.todo/item' entity='todo:1'></tonk-display>";
        let display = host.display(markup).await;
        draw(&display, says("1", "one")).await;

        let nothing = js(&begin("2", &[]));
        call(&display, "draw", &nothing, &json!({ "reconnect": true }));
        settle().await;
        assert_eq!(shown(&display), "<p>one</p>", "it may only be late");
        draw(&display, says("3", "still one")).await;
        assert_eq!(shown(&display), "<p>still one</p>");
        let failed = js(&json!({ "kind": "network", "message": "gone" }));
        call(&display, "error", &failed, &json!({}));
        assert_eq!(state_of(&display), "offline");
        assert_eq!(shown(&display), "<p>still one</p>");

        display.set_attribute("entity", "todo:2").unwrap();
        settle().await;
        assert_eq!(host.asked(1)["entity"], json!("todo:2"));
        let root = display.query_selector("tonk-view").unwrap().unwrap();
        assert!(root.has_attribute("inert"));
        assert!(display.has_attribute(HOLDING));
        draw(&display, says("4", "two")).await;
        assert_eq!(shown(&display), "<p>two</p>");
        assert!(!display.has_attribute(HOLDING));

        display.set_attribute("view", "label").unwrap();
        settle().await;
        assert_eq!(shown(&display), "", "another view starts empty");
        assert_eq!(state_of(&display), "loading");
    }

    /// A space whose move waits for its server says so and what a person can
    /// do, and asks again when they do it.
    #[dialog_common::test]
    async fn it_says_that_a_space_waits_for_a_connection() {
        let host = Host::new();
        let markup = "<tonk-display model='app.todo/item' entity='todo:1'></tonk-display>";
        let display = host.display(markup).await;
        let waits = json!({ "control": "waits-for-connection" });
        call(&display, "notice", &js(&waits), &json!({}));
        assert_eq!(state_of(&display), "waiting");
        let says = display.text_content().unwrap_or_default();
        assert!(says.contains(waits::NO_SERVER.title), "{says}");
        assert!(says.contains(waits::NO_SERVER.message), "{says}");
        assert!(!says.contains(waits::SEND), "{says}");
        assert_eq!(host.asked.length(), 1);

        let button = display.query_selector("button").unwrap().unwrap();
        button.unchecked_into::<HtmlElement>().click();
        settle().await;
        assert_eq!(host.asked(1), host.asked(0));
    }

    /// Without access it says so, and a paused space sends its update when its
    /// person says so.
    #[dialog_common::test]
    async fn it_lets_a_person_send_the_update_of_a_paused_space() {
        // Tonk's own page, whatever page another test here was in.
        let window = web_sys::window().unwrap();
        Reflect::delete_property(&window, &"tonk".into()).unwrap();
        let host = Host::new();
        let markup = "<tonk-display model='app.todo/item' entity='todo:1'></tonk-display>";
        let display = host.display(markup).await;
        let chosen = Array::new();
        let moves = {
            let chosen = chosen.clone();
            Closure::<dyn Fn(CustomEvent)>::new(move |event: CustomEvent| {
                event.prevent_default();
                chosen.push(&Reflect::get(&event.detail(), &"choice".into()).unwrap());
                let done = js_sys::Promise::resolve(&JsValue::from(204));
                Reflect::set(&event.detail(), &"result".into(), &done).unwrap();
            })
        };
        let name = tonk_host::events::MOVE;
        let listener = moves.as_ref().unchecked_ref();
        host.body
            .add_event_listener_with_callback(name, listener)
            .unwrap();

        let waits = json!({ "control": "waits-for-access" });
        call(&display, "notice", &js(&waits), &json!({}));
        assert_eq!(state_of(&display), "waiting");
        let says = display.text_content().unwrap_or_default();
        assert!(says.contains(waits::NO_ACCESS.message), "{says}");
        assert_eq!(display.query_selector_all("button").unwrap().length(), 1);
        assert_eq!(chosen.length(), 0);

        let paused = json!({ "control": "waits-to-send" });
        call(&display, "notice", &js(&paused), &json!({}));
        let says = display.text_content().unwrap_or_default();
        assert!(says.contains(waits::PAUSED.message), "{says}");
        let send = display.query_selector("button").unwrap().unwrap();
        assert_eq!(send.text_content().as_deref(), Some(waits::SEND));
        send.unchecked_into::<HtmlElement>().click();
        settle().await;
        assert_eq!(chosen.get(0), "send");

        // One that takes an update of the app offers no move.
        let outdated = json!({ "control": "update-needed" });
        call(&display, "notice", &js(&outdated), &json!({}));
        let says = display.text_content().unwrap_or_default();
        assert!(says.contains(waits::OUTDATED.message), "{says}");
        assert!(display.query_selector("button").unwrap().is_none());

        // One nobody asked to have converted says so, and is by its button.
        let held = json!({ "control": "earlier-release" });
        call(&display, "notice", &js(&held), &json!({}));
        let says = display.text_content().unwrap_or_default();
        assert!(says.contains(waits::EARLIER_RELEASE.message), "{says}");
        assert_eq!(chosen.length(), 1);
        let button = display.query_selector("button").unwrap().unwrap();
        button.unchecked_into::<HtmlElement>().click();
        settle().await;
        assert_eq!(chosen.get(1), "convert");
    }

    /// A page of a space can't choose a move, so what waits there says why
    /// and offers only what works.
    #[dialog_common::test]
    async fn it_offers_no_move_in_a_page_of_a_space() {
        let host = Host::new();
        let markup = "<tonk-display model='app.todo/item' entity='todo:1'></tonk-display>";
        let display = host.display(markup).await;
        let window = web_sys::window().unwrap();
        let before = Reflect::get(&window, &"tonk".into()).unwrap();
        let mut offered = Vec::new();
        for with in ["main@did:key:zSpace", "main@profile:tonk"] {
            let page = json!({ "context": { "origin": "https://tonk.example", "with": with } });
            Reflect::set(&window, &"tonk".into(), &js(&page)).unwrap();
            for control in ["earlier-release", "waits-to-send"] {
                call(
                    &display,
                    "notice",
                    &js(&json!({ "control": control })),
                    &json!({}),
                );
                assert_eq!(state_of(&display), "waiting");
                offered.push(display.query_selector_all("button").unwrap().length());
            }
        }
        Reflect::set(&window, &"tonk".into(), &before).unwrap();
        assert_eq!(offered, [0, 0, 1, 1]);
    }

    #[dialog_common::test]
    async fn it_says_who_may_not_read_and_what_is_not_here() {
        let host = Host::new();
        let markup = "<tonk-display model='app.todo/item' entity='todo:1'></tonk-display>";
        let display = host.display(markup).await;
        for (status, state) in [(403, "unauthorized"), (404, "unknown")] {
            let detail = json!({ "kind": "network", "message": "no", "status": status });
            call(&display, "error", &js(&detail), &json!({}));
            assert_eq!(state_of(&display), state);
        }
        call(
            &display,
            "notice",
            &js(&json!({ "control": "upgrading" })),
            &json!({}),
        );
        assert_eq!(state_of(&display), "upgrading");
        call(
            &display,
            "notice",
            &js(&json!({ "control": "pending" })),
            &json!({}),
        );
        assert_eq!(state_of(&display), "no-model");
        let display = host.display("<tonk-display model='m' entity='one'></tonk-display>");
        assert_eq!(state_of(&display.await), "malformed");
    }
}
