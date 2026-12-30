//! `<tonk-introspect>` — the overlay that paints what the machine
//! decides.
//!
//! One instance per document, auto-mounted by [`register`]. It does
//! nothing until asked: no gesture is read off the page, and the only
//! thing installed while it is idle is a document `mousemove` listener
//! whose first act is to see that nothing is being picked and return.
//!
//! ## Asking
//!
//! The palette's `inspect` asks. Its handler cannot open anything — it
//! runs in the service worker — so it records the request on the tab's
//! site, and this overlay hears it there (see [`super::request`]).
//! Only the frame whose site that is hears it — the bar's frame, in a
//! space — so it relays a pick down to the frames inside it, and each
//! does the same, the cascade the theme and press signals already
//! travel. A frame answers only if it has displays a reader can see,
//! so the frame holding the page's content picks and the frames around
//! it stay out of the way.
//!
//! Picking outlines every display the reader could mean and tags each
//! with the model it renders. The tags are the suggestions — placed on
//! the things they name rather than in a list that has to be matched
//! back to them. Rest the pointer on a display to preview it; click it
//! or its tag to inspect it. `done` on the pill, or Escape in a focused
//! frame, stops.
//!
//! This replaced holding Alt. A held modifier is a mode you have to
//! keep pressing, and it is read off key events a frame that never had
//! focus does not receive; a command is a mode you enter once, from
//! wherever the palette is.
//!
//! ## The selector
//!
//! There is a second way in, and it is the direct one. The teardrop
//! parked on an inspected display tears off and sticks to whatever it
//! is dropped on, marking it [`SELECTED`]; this overlay watches for the
//! mark and inspects whatever carries it. The FAB study's selector
//! makes the same mark, so when the bar grows its own teardrop nothing
//! here changes. Keeping the seam at an attribute is what lets the two
//! crates stay apart: `tonk-fab` does not know the inspector exists.
//!
//! ## Choosing without taking a gesture
//!
//! While a display is under the pointer, a transparent shield covers
//! it, and a click on the shield chooses it. Because the shield is the
//! overlay's own, the click never reaches the page — so a button being
//! inspected is never also pressed, and nothing has to be swallowed.
//! Hit-testing is by point (`elementsFromPoint`, skipping the overlay
//! host) rather than by event target, because everything in the shadow
//! root retargets to one host and a target test cannot tell the shield
//! from the inspector.
//!
//! ## Marking something with no extent
//!
//! A slot that rendered an empty string has nothing to box, and that
//! is exactly the case an author most wants to see. So a marker is not
//! always a box:
//!
//! - **Extent** — the slot rendered glyphs. Box them.
//! - **Point** — the slot is empty. Find the caret position it would
//!   have occupied (the trailing edge of the previous sibling, the
//!   leading edge of the next, or the parent's content corner) and
//!   draw a tick there.
//! - **Edge** — the slot wrote a property of an element rather than
//!   text. Tick the element's top edge instead of filling it: the
//!   element is where the value went, but the element is not the value.
//!
//! Every marker carries a label badge whatever its placement, so an
//! empty slot is still named. Badges that would collide are pushed
//! down and joined to their anchor by a leader line.

use std::cell::RefCell;
use std::rc::Rc;

use custom_elements::CustomElement;
use js_sys::Function;
use wasm_bindgen::JsCast;
use wasm_bindgen::closure::Closure;
use web_sys::{
    Document, Element, Event, HtmlElement, KeyboardEvent, MouseEvent, Node, Range, ShadowRootMode,
    window,
};

use super::command::Command;
use super::inspect::default_subject;
use super::mode::{Input, Machine, TargetId};
use super::panel::{self, Panel};
use super::recorder::Timeline;
use super::registry;
use super::slot::{Origin, Slot, SlotKind};

/// How long a change flash or a dispatch bounce stays up.
const FLASH_MS: i32 = 700;

/// How often the snapshot is rebuilt while observing, in frames.
/// Positions are recomputed every frame regardless — this is only
/// about re-asking the renderer what its slots are, which catches rows
/// appearing and vanishing.
const RESNAPSHOT_FRAMES: u32 = 30;

/// The most markers painted at once. A directory of a few hundred rows
/// would otherwise put thousands of elements on the layer and make the
/// frame budget the thing being debugged. The readout says when this
/// bit.
const MARKER_CAP: usize = 160;

/// The selector's size, and the FAB study's: a 36 circle with one
/// square corner.
const SELECTOR: f64 = 36.0;

/// Badge geometry, in CSS pixels. The font is monospace at 11px, so a
/// label's width is arithmetic rather than a layout read — which keeps
/// the collision pass off the critical path.
const BADGE_HEIGHT: f64 = 13.0;
const BADGE_CHAR: f64 = 6.2;
const BADGE_PADDING: f64 = 6.0;

/// The element name, in one place.
const NAME: &str = "tonk-introspect";

/// The attribute the FAB's selector stamps on what it was dropped on.
/// Watched as well as set: the chrome marks, the page draws, and this
/// overlay is on both sides of that sentence.
const SELECTED: &str = "data-fabb-selected";

/// The attribute marking what a selector is currently over, while it
/// is out. Transient, unlike [`SELECTED`].
const AIM: &str = "data-fabb-aim";

/// The element.
#[derive(Default)]
pub struct TonkIntrospect {
    inner: RefCell<Option<Rc<RefCell<Overlay>>>>,
    listeners: RefCell<Vec<Bound>>,
    /// Watches the document for the selector's mark. Dropping it
    /// disconnects the observer.
    watcher: RefCell<Option<Watch>>,
    /// The subscription that hears the palette's `inspect`. Dropping it
    /// cancels the subscription.
    listening: Rc<RefCell<Option<super::request::Listening>>>,
}

/// A listener plus the closure owning its JS memory.
struct Bound {
    target: web_sys::EventTarget,
    event: String,
    capture: bool,
    closure: Closure<dyn FnMut(Event)>,
}

impl Drop for Bound {
    fn drop(&mut self) {
        let _ = self.target.remove_event_listener_with_callback_and_bool(
            &self.event,
            self.closure.as_ref().unchecked_ref(),
            self.capture,
        );
    }
}

/// Everything painted, and the state deciding what to paint.
struct Overlay {
    /// The overlay's own host element, so a pointer event that
    /// retargets to it can be told apart from one on the page.
    host: Element,
    /// Everything painted over the page, below the chrome. Markers
    /// live here so the panel is never buried under a badge.
    marks: Element,
    /// A transparent, clickable surface over the tracked display.
    /// Clicking it pins — which is why the overlay needs to take no
    /// gesture from the page at all: a click here never reaches it.
    shield: Element,
    /// The outline around the tracked display.
    outline: Element,
    /// The pin affordance. The one thing on the layer that takes
    /// pointer events.
    pin: Element,
    /// While picking: a tag and an outline per display a reader could
    /// mean. These are the suggestions — on the page, where the thing
    /// is, rather than in a list that has to be matched back to it.
    picks: Element,
    /// The candidates the picks layer is currently drawing.
    candidates: Vec<Candidate>,
    /// While picking: says so, and is the one reliable way out — Escape
    /// only reaches a frame that has focus, and a sealed guest the
    /// pointer has merely crossed does not.
    pill: Element,
    /// The selector: a teardrop that tears off, follows the pointer,
    /// and sticks to whatever it is dropped on.
    drop: Element,
    /// Where the selector is being dragged, while it is.
    tearing: Option<(f64, f64)>,
    /// The element the selector is currently over, marked so the page
    /// can draw it.
    aimed: Option<Element>,
    /// The concept panel.
    panel: Panel,
    machine: Machine,
    /// Displays seen so far, indexed by [`TargetId`].
    targets: Vec<Element>,
    /// What is currently painted.
    painted: Option<Painted>,
    /// `requestAnimationFrame` handle while the loop runs.
    frame: Option<i32>,
    /// The rAF callback, kept alive for as long as the overlay is.
    tick: Option<Function>,
    /// Frames since the snapshot was last rebuilt.
    age: u32,
    /// Whether anything is currently drawn. Together with the
    /// machine's phase this is what keeps an idle pointer free: a
    /// `mousemove` over a page nobody asked to inspect, with nothing
    /// painted, asks for no frame at all.
    painting: bool,
    /// The repeat row the pointer is over, by its stamped subject. In
    /// a directory this is what the panel follows: point at a card,
    /// read that card's values.
    hovered_subject: Option<String>,
    /// The field (or command) a part of the panel is asking to
    /// highlight, while the pointer rests on it. Both halves of the
    /// panel key on the same name, so one value serves a concept row
    /// and a marked span in the template alike.
    focus: Option<String>,
    /// Where the user dragged the panel to, if they did. Otherwise it
    /// places itself away from whatever is being observed.
    panel_at: Option<(f64, f64)>,
    /// A drag in progress: the pointer's offset inside the panel, and
    /// which torn-out section is moving (`None` is the inspector).
    dragging: Option<(f64, f64)>,
    /// The section being dragged, when it is not the inspector.
    dragging_section: Option<super::panel::Section>,
    /// Where the pointer was last seen, so a marker can tell whether
    /// it is the one being rested on.
    pointer: (f64, f64),
    /// The display currently recording, so recording starts and stops
    /// exactly once per observation.
    recording: Option<TargetId>,
}

/// One display offered while picking.
struct Candidate {
    display: Element,
    outline: Element,
    tag: Element,
}

/// The painted state for one observed display.
struct Painted {
    target: TargetId,
    /// Everything the display and its renderer reported, kept so the
    /// panel can redraw for another subject without a full rebuild.
    snapshot: super::slot::Snapshot,
    slots: Vec<Marker>,
    commands: Vec<Marker>,
    /// A fingerprint of what was described, so an unchanged snapshot
    /// reuses its markers and keeps their identity intact.
    signature: String,
    /// Whether the marker cap truncated what is drawn.
    truncated: bool,
    /// Where the display is in its recorded history.
    timeline: Timeline,
}

/// One painted marker: the tick or box on the thing, the badge naming
/// it, and the leader joining them when the badge had to move.
struct Marker {
    mark: Element,
    badge: Element,
    leader: Element,
    /// What the marker tracks. A slot tracks the node it wrote into; a
    /// command tracks the element that binds it.
    anchor: Node,
    /// How to place it, decided by what it is.
    style: MarkerStyle,
    /// The badge text, fixed at build time.
    label: String,
    /// What the panel would name to highlight this marker: the fields
    /// a slot reads, or the command an interaction posts.
    keys: Vec<String>,
    /// The binding a command marker stands for, so the inspector can
    /// list it without re-walking the DOM. `None` for a slot.
    command: Option<Command>,
}

/// What kind of thing a marker is tracking.
enum MarkerStyle {
    /// A text slot: box its glyphs, or tick its caret when empty.
    Text,
    /// A slot that wrote an element property: tick the element's edge.
    Property,
    /// A bound interaction: outline the element that binds it.
    Interaction,
}

/// Where a marker goes this frame.
enum Placement {
    /// Box a region.
    Extent {
        left: f64,
        top: f64,
        width: f64,
        height: f64,
    },
    /// Tick a caret position — something with no extent of its own.
    Point { left: f64, top: f64, height: f64 },
    /// Tick an element's top edge.
    Edge { left: f64, top: f64, width: f64 },
    /// Nothing on screen.
    Offscreen,
}

impl Placement {
    /// Whether the pointer is inside this placement, with a little
    /// slack so a two-pixel caret is still restable.
    fn contains(&self, x: f64, y: f64) -> bool {
        const SLACK: f64 = 3.0;
        let (left, top, width, height) = match *self {
            Placement::Extent {
                left,
                top,
                width,
                height,
            } => (left, top, width, height),
            Placement::Point { left, top, height } => (left, top, 2.0, height),
            Placement::Edge { left, top, width } => (left, top, width, 2.0),
            Placement::Offscreen => return false,
        };
        x >= left - SLACK
            && x <= left + width + SLACK
            && y >= top - SLACK
            && y <= top + height + SLACK
    }

    /// How big it is, for picking the innermost of several under the
    /// pointer.
    fn area(&self) -> f64 {
        match *self {
            Placement::Extent { width, height, .. } => width * height,
            Placement::Point { height, .. } => 2.0 * height,
            Placement::Edge { width, .. } => width * 2.0,
            Placement::Offscreen => f64::MAX,
        }
    }

    /// Where the badge wants to sit, and where its leader would start.
    fn anchor(&self) -> Option<(f64, f64)> {
        match *self {
            Placement::Extent { left, top, .. } | Placement::Point { left, top, .. } => {
                Some((left, top))
            }
            Placement::Edge { left, top, .. } => Some((left, top)),
            Placement::Offscreen => None,
        }
    }
}

impl CustomElement for TonkIntrospect {
    fn shadow() -> bool {
        false
    }

    fn observed_attributes() -> &'static [&'static str] {
        &[]
    }

    fn inject_children(&mut self, _this: &HtmlElement) {}

    fn connected_callback(&mut self, this: &HtmlElement) {
        let host: Element = this.clone().into();
        let Some(document) = window().and_then(|w| w.document()) else {
            return;
        };
        let Some(overlay) = Overlay::build(&host, &document) else {
            return;
        };
        let overlay = Rc::new(RefCell::new(overlay));
        *self.inner.borrow_mut() = Some(overlay.clone());
        install_tick(&overlay);
        *self.listeners.borrow_mut() = install_listeners(&document, &overlay);
        watch_selection(&document, &overlay, &mut self.watcher.borrow_mut());
        // Something may already be selected when the overlay mounts.
        follow_selection(&document, &overlay);
        // The palette's `inspect`, heard through the tab's site.
        let weak = Rc::downgrade(&overlay);
        super::request::listen(
            &host,
            self.listening.clone(),
            Rc::new(move || {
                if let Some(overlay) = weak.upgrade() {
                    start_picking(&overlay);
                }
            }),
        );
    }

    fn disconnected_callback(&mut self, _this: &HtmlElement) {
        self.listeners.borrow_mut().clear();
        self.watcher.borrow_mut().take();
        self.listening.borrow_mut().take();
        if let Some(overlay) = self.inner.borrow_mut().take() {
            overlay.borrow_mut().clear();
        }
        registry::set_armed(false);
    }

    fn attribute_changed_callback(
        &mut self,
        _this: &HtmlElement,
        _name: String,
        _old: Option<String>,
        _new: Option<String>,
    ) {
    }
}

/// Register `<tonk-introspect>` and mount one into the document.
///
/// Mounting is automatic because the whole point is that the hood
/// opens without preparation — you type `inspect` while looking at
/// something wrong, in whatever frame it happens to be rendering in.
/// Remove the element to opt out; nothing re-adds it.
pub fn register() {
    let Some(win) = window() else {
        return;
    };
    if win.custom_elements().get(NAME).is_undefined() {
        TonkIntrospect::define(NAME);
        super::request::install_shims(NAME);
    }
    let Some(document) = win.document() else {
        return;
    };
    if document.query_selector(NAME).ok().flatten().is_some() {
        return;
    }
    let Some(body) = document.body() else {
        return;
    };
    if let Ok(element) = document.create_element(NAME) {
        let _ = body.append_child(&element);
    }
}

impl Overlay {
    fn build(host: &Element, document: &Document) -> Option<Self> {
        let root = host.shadow_root().or_else(|| {
            host.attach_shadow(&web_sys::ShadowRootInit::new(ShadowRootMode::Open))
                .ok()
        })?;
        let style = document.create_element("style").ok()?;
        style.set_text_content(Some(&format!("{CSS}{}", super::panel::CSS)));
        let _ = root.append_child(&style);

        let layer = element(document, "div", "layer")?;
        let outline = element(document, "div", "outline")?;
        let pin = element(document, "button", "pin")?;
        pin.set_text_content(Some("pin"));
        let picks = element(document, "div", "picks")?;
        let pill = element(document, "div", "pill")?;
        let pill_text = element(document, "span", "pill-text")?;
        pill_text.set_text_content(Some("inspect \u{00b7} choose a display"));
        let stop = element(document, "button", "pill-stop")?;
        stop.set_text_content(Some("done"));
        let _ = stop.set_attribute("data-action", "stop");
        let _ = pill.append_child(&pill_text);
        let _ = pill.append_child(&stop);
        let drop = element(document, "div", "drop")?;
        let _ = drop.set_attribute("title", "drag onto a display to stick the inspector to it");
        let marks = element(document, "div", "marks")?;
        let shield = element(document, "div", "shield")?;
        let _ = shield.set_attribute("title", "click to pin this display");
        // Order is z-order: marks under the chrome, the panel over
        // everything. A badge drawn across the panel was the reported
        // symptom of getting this wrong.
        let _ = layer.append_child(&marks);
        let _ = layer.append_child(&shield);
        let _ = layer.append_child(&picks);
        let _ = layer.append_child(&pill);
        let _ = layer.append_child(&outline);
        let _ = layer.append_child(&pin);
        let _ = layer.append_child(&drop);
        let _ = root.append_child(&layer);
        let panel = Panel::build(document, &layer)?;

        Some(Self {
            host: host.clone(),
            marks,
            shield,
            outline,
            pin,
            picks,
            candidates: Vec::new(),
            pill,
            drop,
            tearing: None,
            aimed: None,
            panel,
            machine: Machine::default(),
            targets: Vec::new(),
            painted: None,
            frame: None,
            tick: None,
            age: 0,
            painting: false,
            hovered_subject: None,
            focus: None,
            panel_at: None,
            dragging: None,
            dragging_section: None,
            pointer: (-1.0, -1.0),
            recording: None,
        })
    }

    /// The id for `host`, assigning one if this is the first sighting.
    fn target_of(&mut self, host: &Element) -> TargetId {
        if let Some(index) = self
            .targets
            .iter()
            .position(|seen| seen.is_same_node(Some(host.as_ref())))
        {
            return index as TargetId;
        }
        self.targets.push(host.clone());
        (self.targets.len() - 1) as TargetId
    }

    fn element(&self, target: TargetId) -> Option<&Element> {
        self.targets.get(target as usize)
    }

    /// Tear every painted thing down and disarm.
    fn clear(&mut self) {
        if !self.painting {
            return;
        }
        self.painting = false;
        self.drop_painted();
        hide(&self.outline);
        hide(&self.pin);
        hide(&self.shield);
        hide(&self.drop);
        hide(&self.pill);
        self.drop_candidates();
        if let Some(aimed) = self.aimed.take() {
            let _ = aimed.remove_attribute(AIM);
        }
        self.tearing = None;
        self.panel.hide();
        self.focus = None;
        self.hovered_subject = None;
        registry::set_armed(false);
        // Nothing holds a `TargetId` now, so the table can be
        // renumbered: drop the displays that have since detached
        // rather than keep their subtrees alive for the session.
        self.targets.retain(|target| target.is_connected());
        if let Some(handle) = self.frame.take()
            && let Some(win) = window()
        {
            let _ = win.cancel_animation_frame(handle);
        }
    }

    fn drop_candidates(&mut self) {
        for candidate in self.candidates.drain(..) {
            candidate.outline.remove();
            candidate.tag.remove();
        }
    }

    fn drop_painted(&mut self) {
        if let Some(painted) = self.painted.take() {
            for marker in painted.slots.into_iter().chain(painted.commands) {
                marker.mark.remove();
                marker.badge.remove();
                marker.leader.remove();
            }
        }
    }
}

fn element(document: &Document, tag: &str, class: &str) -> Option<Element> {
    let element = document.create_element(tag).ok()?;
    let _ = element.set_attribute("class", class);
    Some(element)
}

fn hide(element: &Element) {
    let _ = element.set_attribute("style", "display:none");
}

fn install_listeners(document: &Document, overlay: &Rc<RefCell<Overlay>>) -> Vec<Bound> {
    let mut bound = Vec::new();
    let target: web_sys::EventTarget = document.clone().into();

    bound.push(listen(
        &target,
        "mousemove",
        true,
        overlay,
        |overlay, event| {
            let Some(mouse) = event.dyn_ref::<MouseEvent>() else {
                return;
            };
            // A drag owns the pointer outright.
            if overlay.borrow().dragging.is_some() {
                drag_panel(overlay, mouse);
                return;
            }
            // So does a tear, and it aims as it goes.
            if overlay.borrow().tearing.is_some() {
                aim(overlay, mouse);
                return;
            }
            // The whole cost of a closed hood. Everything below this
            // hit-tests the document, so nothing below it may run on
            // the mousemoves of a page nobody is inspecting. Not
            // asked, with nothing painted, means there is neither
            // anything to start nor anything to stop.
            if !overlay.borrow().machine.is_active() && !overlay.borrow().painting {
                return;
            }
            // Resting on the panel or the pin is not leaving the
            // display; without this the outline vanishes the moment
            // the pointer crosses onto either.
            if on_chrome(overlay, mouse) {
                return;
            }
            // Sticky: the subject only changes when the pointer is
            // over a row, so walking off a card towards the panel
            // keeps the panel on the card you came from — which is
            // the reason you were walking towards it.
            overlay.borrow_mut().pointer = (mouse.client_x(), mouse.client_y());
            if let Some(subject) = subject_under(overlay, mouse) {
                overlay.borrow_mut().hovered_subject = Some(subject);
            }
            let over = display_under(overlay, mouse).map(|host| {
                let mut state = overlay.borrow_mut();
                state.target_of(&host)
            });
            let input = Input::Pointer {
                over,
                at: js_sys::Date::now(),
            };
            overlay.borrow_mut().machine.apply(input);
        },
    ));

    bound.push(listen(
        &target,
        "keydown",
        true,
        overlay,
        |overlay, event| {
            let Some(key) = event.dyn_ref::<KeyboardEvent>() else {
                return;
            };
            if key.key() == "Escape" {
                overlay.borrow_mut().machine.apply(Input::Clear);
            }
        },
    ));

    // A tag names a display; clicking it inspects that display. The
    // way to choose one the pointer cannot easily reach — a card under
    // another, or one behind the inspector.
    let picks = overlay.borrow().picks.clone();
    bound.push(listen(
        picks.as_ref(),
        "click",
        false,
        overlay,
        |overlay, event| {
            event.stop_propagation();
            let index = event
                .target()
                .and_then(|target| target.dyn_into::<Element>().ok())
                .and_then(|element| element.closest(".tag").ok().flatten())
                .and_then(|tag| tag.get_attribute("data-candidate"))
                .and_then(|index| index.parse::<usize>().ok());
            let display = index.and_then(|index| {
                overlay
                    .borrow()
                    .candidates
                    .get(index)
                    .map(|candidate| candidate.display.clone())
            });
            if let Some(display) = display {
                let over = overlay.borrow_mut().target_of(&display);
                overlay.borrow_mut().machine.apply(Input::Choose { over });
            }
        },
    ));

    // The pill's `done`: stop picking, and let go of anything held.
    let pill = overlay.borrow().pill.clone();
    bound.push(listen(
        pill.as_ref(),
        "click",
        false,
        overlay,
        |overlay, event| {
            event.stop_propagation();
            let stopping = event
                .target()
                .and_then(|target| target.dyn_into::<Element>().ok())
                .is_some_and(|element| element.matches("[data-action=stop]").unwrap_or(false));
            if stopping {
                overlay.borrow_mut().machine.apply(Input::Clear);
            }
        },
    ));

    // A pick relayed from the frame above: this frame's site is not the
    // one `inspect` was recorded on, so this is how it hears.
    if let Some(win) = window() {
        let target: web_sys::EventTarget = win.into();
        bound.push(listen(
            &target,
            "message",
            false,
            overlay,
            |overlay, event| {
                if is_relayed_pick(event) {
                    start_picking(overlay);
                }
            },
        ));
    }

    // The shield: the whole tracked display, clickable. This is the
    // big hit target — the pin is only its label — and because it is
    // overlay chrome the click never reaches the page, so no gesture
    // has to be taken from it or swallowed.
    let shield = overlay.borrow().shield.clone();
    bound.push(listen(
        shield.as_ref(),
        "click",
        false,
        overlay,
        |overlay, event| {
            event.stop_propagation();
            let over = overlay.borrow().machine.highlighted();
            if let Some(over) = over {
                overlay.borrow_mut().machine.apply(Input::Choose { over });
            }
        },
    ));

    // A torn-out section drags by its own header, through the same
    // path as the inspector — one drag, two kinds of thing to move.
    bound.push(listen(
        &target,
        "mousedown",
        true,
        overlay,
        |overlay, event| {
            let Some(mouse) = event.dyn_ref::<MouseEvent>() else {
                return;
            };
            let Some(section) = event
                .target()
                .and_then(|target| target.dyn_into::<Element>().ok())
                .and_then(|element| Panel::window_of(&element))
            else {
                return;
            };
            let Some(at) = overlay.borrow().panel.window_at(section) else {
                return;
            };
            event.prevent_default();
            let mut state = overlay.borrow_mut();
            state.dragging_section = Some(section);
            state.dragging = Some((mouse.client_x() - at.0, mouse.client_y() - at.1));
        },
    ));

    // The selector. Press it and it tears off the inspector and
    // follows the pointer; let go and it sticks to whatever it is
    // over, by setting the same attribute the FAB's teardrop would.
    let drop = overlay.borrow().drop.clone();
    bound.push(listen(
        drop.as_ref(),
        "mousedown",
        false,
        overlay,
        |overlay, event| {
            let Some(mouse) = event.dyn_ref::<MouseEvent>() else {
                return;
            };
            event.prevent_default();
            event.stop_propagation();
            overlay.borrow_mut().tearing = Some((mouse.client_x(), mouse.client_y()));
        },
    ));

    // Dragging the panel by its header.
    let head = overlay.borrow().panel.head().clone();
    bound.push(listen(
        head.as_ref(),
        "mousedown",
        false,
        overlay,
        |overlay, event| {
            let Some(mouse) = event.dyn_ref::<MouseEvent>() else {
                return;
            };
            if mouse
                .target()
                .and_then(|target| target.dyn_into::<Element>().ok())
                .is_some_and(|element| element.matches(".close").unwrap_or(false))
            {
                return;
            }
            event.prevent_default();
            let rect = overlay.borrow().panel.root().get_bounding_client_rect();
            let mut state = overlay.borrow_mut();
            state.dragging_section = None;
            state.dragging = Some((
                mouse.client_x() - rect.left(),
                mouse.client_y() - rect.top(),
            ));
        },
    ));
    bound.push(listen(
        &target,
        "mouseup",
        true,
        overlay,
        |overlay, event| {
            {
                let mut state = overlay.borrow_mut();
                state.dragging = None;
                state.dragging_section = None;
            }
            if overlay.borrow().tearing.is_some() {
                if let Some(mouse) = event.dyn_ref::<MouseEvent>() {
                    stick(overlay, mouse);
                }
                overlay.borrow_mut().tearing = None;
            }
        },
    ));

    // The pin itself. Bubble phase on the button, so nothing on the
    // page is involved at all.
    let pin = overlay.borrow().pin.clone();
    bound.push(listen(
        pin.as_ref(),
        "click",
        false,
        overlay,
        |overlay, event| {
            event.stop_propagation();
            let over = overlay.borrow().machine.highlighted();
            if let Some(over) = over {
                overlay.borrow_mut().machine.apply(Input::Choose { over });
            }
        },
    ));

    // The panel. Its rows highlight the slots they name while the
    // pointer rests on them, and its close button stops observing.
    let root = overlay.borrow().panel.root().clone();
    bound.push(listen(
        root.as_ref(),
        "mouseover",
        false,
        overlay,
        |overlay, event| {
            let focus = event
                .target()
                .and_then(|target| target.dyn_into::<Element>().ok())
                .and_then(|element| panel::field_of(&element));
            overlay.borrow_mut().focus = focus;
        },
    ));
    bound.push(listen(
        root.as_ref(),
        "mouseleave",
        false,
        overlay,
        |overlay, _event| {
            overlay.borrow_mut().focus = None;
        },
    ));
    bound.push(listen(
        root.as_ref(),
        "click",
        false,
        overlay,
        |overlay, event| {
            event.stop_propagation();
            let Some(target) = event
                .target()
                .and_then(|target| target.dyn_into::<Element>().ok())
            else {
                return;
            };
            if target.matches(".close").unwrap_or(false) {
                overlay.borrow_mut().machine.apply(Input::Clear);
                return;
            }
            if let Some(section) = Panel::section_of(&target) {
                overlay.borrow_mut().panel.toggle(section);
                return;
            }
            if let Some(facet) = Panel::facet_of(&target) {
                overlay.borrow_mut().panel.select_facet(&facet);
                return;
            }
            if let Some(command) = Panel::command_of(&target) {
                overlay.borrow_mut().panel.select_command(&command);
                return;
            }
            if let Some(section) = Panel::detach_of(&target) {
                overlay.borrow_mut().panel.detach(section);
                return;
            }
            if let Some(part) = Panel::part_of(&target) {
                overlay.borrow_mut().panel.select_part(&part);
                return;
            }
            if let Some(action) = Panel::action_of(&target) {
                transport(overlay, &action);
            }
        },
    ));

    bound
}

/// The repeat row's subject under a pointer event. The renderer stamps
/// `data-this` on every row root, so this is a read of what the render
/// pass already wrote.
fn subject_under(overlay: &Rc<RefCell<Overlay>>, event: &MouseEvent) -> Option<String> {
    under(overlay, event)
        .and_then(|element| element.closest("[data-this]").ok().flatten())
        .and_then(|row| row.get_attribute("data-this"))
        .filter(|subject| !subject.is_empty())
}

/// An installed `MutationObserver`, disconnected on drop.
struct Watch {
    observer: web_sys::MutationObserver,
    _closure: Closure<dyn FnMut(js_sys::Array, web_sys::MutationObserver)>,
}

impl Drop for Watch {
    fn drop(&mut self) {
        self.observer.disconnect();
    }
}

/// Watch the document for the selector's mark landing on anything.
///
/// An attribute observer rather than an event listener, because the
/// mark is state rather than a moment: it may already be set when the
/// overlay mounts, it survives a re-render, and whatever sets it does
/// not have to know to announce it.
fn watch_selection(document: &Document, overlay: &Rc<RefCell<Overlay>>, slot: &mut Option<Watch>) {
    let overlay_for_closure = overlay.clone();
    let document_for_closure = document.clone();
    let closure = Closure::wrap(Box::new(
        move |_records: js_sys::Array, _observer: web_sys::MutationObserver| {
            follow_selection(&document_for_closure, &overlay_for_closure);
        },
    )
        as Box<dyn FnMut(js_sys::Array, web_sys::MutationObserver)>);
    let Ok(observer) = web_sys::MutationObserver::new(closure.as_ref().unchecked_ref()) else {
        return;
    };
    let options = web_sys::MutationObserverInit::new();
    options.set_subtree(true);
    options.set_attributes(true);
    let filter = js_sys::Array::new();
    filter.push(&SELECTED.into());
    options.set_attribute_filter(&filter);
    if observer
        .observe_with_options(document.as_ref(), &options)
        .is_ok()
    {
        *slot = Some(Watch {
            observer,
            _closure: closure,
        });
    }
}

/// Pin the inspector on whatever the selector marked, or release it
/// when the mark goes away.
fn follow_selection(document: &Document, overlay: &Rc<RefCell<Overlay>>) {
    let selected = document
        .query_selector(&format!("[{SELECTED}]"))
        .ok()
        .flatten()
        .and_then(|element| {
            if element.matches("tonk-display").unwrap_or(false) {
                Some(element)
            } else {
                // Dropped on something inside a display: the display
                // is what there is to inspect.
                element.closest("tonk-display").ok().flatten()
            }
        });
    match selected {
        Some(host) => {
            let over = overlay.borrow_mut().target_of(&host);
            let already = overlay.borrow().machine.observed() == Some(over);
            if !already {
                overlay.borrow_mut().machine.apply(Input::Choose { over });
            }
        }
        None => {
            if overlay.borrow().machine.is_pinned() {
                overlay.borrow_mut().machine.apply(Input::Clear);
            }
        }
    }
    schedule(overlay);
}

/// Whether the pointer is over the panel or the pin — the chrome that
/// must be reachable without the observation evaporating.
///
/// Tested by coordinate rather than by event target. Everything in the
/// overlay's shadow root retargets to one host, so a target test
/// cannot tell the panel from the shield — and the shield covers the
/// display, so treating it as chrome would blind the machine to the
/// pointer crossing onto a display nested inside.
fn on_chrome(overlay: &Rc<RefCell<Overlay>>, mouse: &MouseEvent) -> bool {
    let state = overlay.borrow();
    let x = mouse.client_x();
    let y = mouse.client_y();
    [&state.panel.root().clone(), &state.pin, &state.pill]
        .into_iter()
        .any(|element| {
            let rect = element.get_bounding_client_rect();
            rect.width() > 0.0
                && x >= rect.left()
                && x <= rect.right()
                && y >= rect.top()
                && y <= rect.bottom()
        })
}

fn listen(
    target: &web_sys::EventTarget,
    event: &str,
    capture: bool,
    overlay: &Rc<RefCell<Overlay>>,
    handler: impl Fn(&Rc<RefCell<Overlay>>, &Event) + 'static,
) -> Bound {
    let overlay = overlay.clone();
    let closure = Closure::wrap(Box::new(move |event: Event| {
        handler(&overlay, &event);
        schedule(&overlay);
    }) as Box<dyn FnMut(Event)>);
    let _ = target.add_event_listener_with_callback_and_bool(
        event,
        closure.as_ref().unchecked_ref(),
        capture,
    );
    Bound {
        target: target.clone(),
        event: event.to_owned(),
        capture,
        closure,
    }
}

/// The topmost page element under a pointer event, ignoring the
/// overlay's own chrome.
///
/// Hit-testing by point rather than by `event.target`, because the
/// shield sits over the tracked display and every event target inside
/// it retargets to the overlay host. Point-testing sees past it, which
/// is what lets a shielded display still tell you when the pointer has
/// crossed onto the display nested inside it.
fn under(overlay: &Rc<RefCell<Overlay>>, event: &MouseEvent) -> Option<Element> {
    let document = window()?.document()?;
    let host = overlay.borrow().host.clone();
    let stack = document.elements_from_point(event.client_x() as f32, event.client_y() as f32);
    for index in 0..stack.length() {
        let Ok(element) = stack.get(index).dyn_into::<Element>() else {
            continue;
        };
        if element.is_same_node(Some(host.as_ref())) {
            continue;
        }
        return Some(element);
    }
    None
}

/// The `<tonk-display>` under a pointer event, if any. `closest` gives
/// the innermost one, which is the right answer: a display nested
/// inside another's template is its own thing to inspect.
fn display_under(overlay: &Rc<RefCell<Overlay>>, event: &MouseEvent) -> Option<Element> {
    under(overlay, event).and_then(|element| element.closest("tonk-display").ok().flatten())
}

/// Keep exactly one display recording: the observed one.
///
/// Recording is not free — a frame is a whole folded state — so it
/// runs only while a display is being looked at, and stops the moment
/// attention moves. A display released while held is put back live
/// first, so walking away never leaves a page frozen on an old frame
/// with nothing on screen to say why.
fn follow_recording(overlay: &Rc<RefCell<Overlay>>, observed: Option<TargetId>) {
    let previous = overlay.borrow().recording;
    if previous == observed {
        return;
    }
    if let Some(previous) = previous
        && let Some(host) = overlay.borrow().element(previous).cloned()
        && let Some(control) = registry::control(&host)
    {
        control(registry::Control::Seek(None));
        control(registry::Control::Record(false));
    }
    if let Some(observed) = observed
        && let Some(host) = overlay.borrow().element(observed).cloned()
        && let Some(control) = registry::control(&host)
    {
        control(registry::Control::Record(true));
    }
    overlay.borrow_mut().recording = observed;
}

/// Send a transport action to the display being observed.
fn transport(overlay: &Rc<RefCell<Overlay>>, action: &str) {
    let host = {
        let state = overlay.borrow();
        state
            .machine
            .observed()
            .and_then(|target| state.element(target).cloned())
    };
    let Some(host) = host else {
        return;
    };
    let Some(control) = registry::control(&host) else {
        return;
    };
    let held = overlay
        .borrow()
        .painted
        .as_ref()
        .is_some_and(|painted| painted.timeline.is_held());
    control(match action {
        "hold" if held => registry::Control::Seek(None),
        "hold" => registry::Control::Hold,
        "live" => registry::Control::Seek(None),
        "step-back" => registry::Control::Step(-1),
        "step-forward" => registry::Control::Step(1),
        _ => return,
    });
    // The frame just changed under us; rebuild rather than wait for
    // the resnapshot cadence, so stepping feels like stepping.
    if let Some(painted) = overlay.borrow_mut().painted.as_mut() {
        painted.signature.clear();
    }
    overlay.borrow_mut().age = u32::MAX;
}

/// Follow the pointer with the torn-off selector, marking what it is
/// over so the page can draw it.
///
/// [`AIM`] and [`SELECTED`] are the FAB study's contract, and this
/// honours both ends of it: while the selector is out the chrome marks
/// what it points at, and the page — including this overlay — draws.
/// Building the teardrop here rather than waiting on `tonk-fab` costs
/// nothing later: when the bar grows its own, it sets the same
/// attribute and everything downstream already works.
fn aim(overlay: &Rc<RefCell<Overlay>>, mouse: &MouseEvent) {
    let (x, y) = (mouse.client_x(), mouse.client_y());
    overlay.borrow_mut().tearing = Some((x, y));
    let target = display_under(overlay, mouse);
    let previous = overlay.borrow().aimed.clone();
    if previous
        .as_ref()
        .map(|element| element.is_same_node(target.as_ref().map(|t| t.as_ref())))
        == Some(true)
    {
        return;
    }
    if let Some(previous) = previous {
        let _ = previous.remove_attribute(AIM);
    }
    if let Some(target) = &target {
        let _ = target.set_attribute(AIM, "");
    }
    overlay.borrow_mut().aimed = target;
}

/// Let go: stick the inspector to whatever the selector is over.
fn stick(overlay: &Rc<RefCell<Overlay>>, mouse: &MouseEvent) {
    if let Some(aimed) = overlay.borrow_mut().aimed.take() {
        let _ = aimed.remove_attribute(AIM);
    }
    let Some(host) = display_under(overlay, mouse) else {
        // Dropped on nothing: let go of whatever was stuck, which is
        // how the selector is put away.
        if let Some(document) = window().and_then(|w| w.document())
            && let Ok(Some(previous)) = document.query_selector(&format!("[{SELECTED}]"))
        {
            let _ = previous.remove_attribute(SELECTED);
        }
        return;
    };
    if let Some(document) = window().and_then(|w| w.document())
        && let Ok(Some(previous)) = document.query_selector(&format!("[{SELECTED}]"))
    {
        let _ = previous.remove_attribute(SELECTED);
    }
    // Setting the mark is all this does. The observer installed in
    // `watch_selection` notices and pins the inspector, exactly as it
    // would for a mark set by anything else.
    let _ = host.set_attribute(SELECTED, "");
}

/// Move the panel under a dragging pointer, clamped to the viewport
/// so it cannot be dropped somewhere unreachable.
fn drag_panel(overlay: &Rc<RefCell<Overlay>>, mouse: &MouseEvent) {
    let Some(win) = window() else {
        return;
    };
    let (offset_x, offset_y) = match overlay.borrow().dragging {
        Some(offset) => offset,
        None => return,
    };
    let rect = overlay.borrow().panel.root().get_bounding_client_rect();
    let width = win
        .inner_width()
        .ok()
        .and_then(|v| v.as_f64())
        .unwrap_or(0.0);
    let height = win
        .inner_height()
        .ok()
        .and_then(|v| v.as_f64())
        .unwrap_or(0.0);
    let left = (mouse.client_x() - offset_x).clamp(0.0, (width - rect.width()).max(0.0));
    let top = (mouse.client_y() - offset_y).clamp(0.0, (height - rect.height()).max(0.0));
    let section = overlay.borrow().dragging_section;
    match section {
        Some(section) => overlay.borrow_mut().panel.move_window(section, (left, top)),
        None => overlay.borrow_mut().panel_at = Some((left, top)),
    }
}

/// Where the panel sits: where it was dragged, else the corner
/// furthest from what is being observed.
///
/// A fixed corner is wrong as often as it is right — half the time it
/// covers the very thing you asked it about. Choosing the diagonally
/// opposite corner is not a layout engine, but it is right far more
/// often, and dragging covers the rest.
fn panel_position(overlay: &Overlay, display: Option<&Element>) -> String {
    if let Some((left, top)) = overlay.panel_at {
        return format!("left:{left}px;top:{top}px;right:auto;bottom:auto");
    }
    let Some(win) = window() else {
        return "right:8px;bottom:8px".to_owned();
    };
    let width = win
        .inner_width()
        .ok()
        .and_then(|v| v.as_f64())
        .unwrap_or(0.0);
    let height = win
        .inner_height()
        .ok()
        .and_then(|v| v.as_f64())
        .unwrap_or(0.0);
    let Some(rect) = display.map(|display| display.get_bounding_client_rect()) else {
        return "right:8px;bottom:8px".to_owned();
    };
    // Ties break toward the bottom right. A display that fills the
    // viewport has its centre exactly at the middle, and the top left is
    // where its own name chip and the pick's tags sit — the one corner
    // the inspector must not land on.
    let horizontal = if rect.left() + rect.width() / 2.0 <= width / 2.0 {
        "right:8px;left:auto"
    } else {
        "left:8px;right:auto"
    };
    let vertical = if rect.top() + rect.height() / 2.0 <= height / 2.0 {
        "bottom:8px;top:auto"
    } else {
        "top:8px;bottom:auto"
    };
    format!("{horizontal};{vertical}")
}

/// Build the rAF callback once and stash it on the overlay.
fn install_tick(overlay: &Rc<RefCell<Overlay>>) {
    let weak = Rc::downgrade(overlay);
    let closure = Closure::wrap(Box::new(move || {
        let Some(overlay) = weak.upgrade() else {
            return;
        };
        overlay.borrow_mut().frame = None;
        paint(&overlay);
    }) as Box<dyn FnMut()>);
    let function: Function = closure.as_ref().unchecked_ref::<Function>().clone();
    closure.forget();
    overlay.borrow_mut().tick = Some(function);
}

/// Ask for a frame, unless one is already pending.
fn schedule(overlay: &Rc<RefCell<Overlay>>) {
    let Some(win) = window() else {
        return;
    };
    let mut state = overlay.borrow_mut();
    if state.frame.is_some() {
        return;
    }
    // Nothing tracked and nothing drawn — there is no frame to paint.
    if !state.machine.is_active() && !state.painting {
        return;
    }
    let Some(tick) = state.tick.clone() else {
        return;
    };
    state.frame = win.request_animation_frame(tick.unchecked_ref()).ok();
}

/// One frame: advance the dwell timer, reconcile what is painted with
/// what the machine wants painted, and reposition everything.
fn paint(overlay: &Rc<RefCell<Overlay>>) {
    {
        let mut state = overlay.borrow_mut();
        let at = js_sys::Date::now();
        state.machine.apply(Input::Tick { at });
    }

    let (highlighted, observed) = {
        let state = overlay.borrow();
        (state.machine.highlighted(), state.machine.observed())
    };

    registry::set_armed(observed.is_some());
    follow_recording(overlay, observed);

    if !overlay.borrow().machine.is_active() {
        overlay.borrow_mut().clear();
        return;
    }
    overlay.borrow_mut().painting = true;

    paint_picks(overlay);
    paint_frame(overlay, highlighted);
    paint_selector(overlay);
    match observed {
        Some(target) => paint_observation(overlay, target),
        None => {
            let mut state = overlay.borrow_mut();
            state.drop_painted();
            state.panel.hide();
        }
    }

    // Keep the loop alive while anything is tracked: positions follow
    // scrolling and layout, and a pinned observation has no pointer
    // events to drive it.
    schedule(overlay);
}

/// The outline around the tracked display, and the pin hanging off it.
fn paint_frame(overlay: &Rc<RefCell<Overlay>>, target: Option<TargetId>) {
    let state = overlay.borrow();
    let Some(element) = target.and_then(|target| state.element(target)) else {
        hide(&state.outline);
        hide(&state.pin);
        hide(&state.shield);
        return;
    };
    let rect = element.get_bounding_client_rect();
    let box_style = format!(
        "display:block;left:{}px;top:{}px;width:{}px;height:{}px",
        rect.left(),
        rect.top(),
        rect.width(),
        rect.height()
    );
    let _ = state.outline.set_attribute("style", &box_style);
    let _ = state.shield.set_attribute("style", &box_style);
    let latched = state.machine.is_pinned();
    let _ = state
        .outline
        .set_attribute("class", if latched { "outline pinned" } else { "outline" });
    let _ = state.shield.set_attribute(
        "title",
        if latched {
            "click to stop pinning this display"
        } else {
            "click to pin this display"
        },
    );

    // Inside the outline's top-left, overlapping the display rather
    // than floating above it. Outside, the walk to reach it crosses
    // page that is not a display, and every step of that walk used to
    // read as giving up — which made the pin, and so pinning at all,
    // unreachable. The leave grace covers the rest of the gap; this
    // removes most of it.
    let top = rect.top();
    // Name the thing, not the gesture. The box on its own does not
    // say what it is, which was the first thing a reader asked.
    let model = element
        .get_attribute("model")
        .filter(|model| !model.is_empty())
        .unwrap_or_else(|| "tonk-display".to_owned());
    state.pin.set_text_content(Some(&if latched {
        format!("\u{1f4cc} {model}")
    } else {
        format!("tonk-display \u{00b7} {model}")
    }));
    let _ = state
        .pin
        .set_attribute("class", if latched { "pin pinned" } else { "pin" });
    let _ = state.pin.set_attribute(
        "style",
        &format!("display:block;left:{}px;top:{top}px", rect.left()),
    );
}

/// The smallest display worth offering, in CSS pixels a side. Below
/// this a tag would be bigger than the thing it names.
const CANDIDATE_MIN: f64 = 16.0;

/// The most displays offered at once. A directory of hundreds of cards
/// would otherwise bury the page in tags.
const CANDIDATE_CAP: usize = 48;

/// Tag geometry, in CSS pixels.
const TAG_HEIGHT: f64 = 17.0;

/// Start picking, if this frame has anything to pick.
///
/// Every frame the pick reaches considers it, and the frame the reader
/// means is the one whose displays they can see. A frame whose displays
/// are all hidden under a nested guest — the bar's frame, under the
/// space it hosts — has nothing to offer, and stays out of the way
/// rather than drawing a second picker over the first.
fn start_picking(overlay: &Rc<RefCell<Overlay>>) {
    // Pass it down first, whether or not this frame answers. The frame
    // that heard `inspect` is the one whose site the command named — the
    // bar's — and the content is usually a frame below it with a site of
    // its own, which therefore never hears the request at all.
    relay_pick();
    if candidates_in(overlay).is_empty() {
        return;
    }
    overlay.borrow_mut().machine.apply(Input::Pick);
    schedule(overlay);
}

/// What a frame tells the frames inside it to start picking.
const RELAY: &str = "__tonkIntrospect";

/// Tell every frame directly inside this one to start picking. Each
/// does the same in turn, so one message reaches every depth — the
/// cascade the theme and press signals already travel.
fn relay_pick() {
    let Some(document) = window().and_then(|w| w.document()) else {
        return;
    };
    let Ok(frames) = document.query_selector_all("iframe") else {
        return;
    };
    let message = js_sys::Object::new();
    let _ = js_sys::Reflect::set(&message, &RELAY.into(), &"pick".into());
    for index in 0..frames.length() {
        let Some(frame) = frames
            .item(index)
            .and_then(|node| node.dyn_into::<web_sys::HtmlIFrameElement>().ok())
        else {
            continue;
        };
        if let Some(child) = frame.content_window() {
            let _ = child.post_message(&message, "*");
        }
    }
}

/// Whether a `message` event is the relay, sent by this frame's parent.
/// Only the parent: a sibling or a page this frame happens to embed has
/// no business starting a pick here.
fn is_relayed_pick(event: &Event) -> bool {
    let Some(win) = window() else {
        return false;
    };
    let from_parent = match (js_sys::Reflect::get(event, &"source".into()), win.parent()) {
        (Ok(source), Ok(Some(parent))) => js_sys::Object::is(&source, &parent),
        _ => false,
    };
    from_parent
        && js_sys::Reflect::get(event, &"data".into())
            .ok()
            .and_then(|data| js_sys::Reflect::get(&data, &RELAY.into()).ok())
            .and_then(|value| value.as_string())
            .is_some_and(|value| value == "pick")
}

/// Every display in this frame a reader could mean: laid out, at least
/// partly on screen, and not covered by something else at its visible
/// centre. Covered is the case that matters — the bar's frame lays out
/// displays that a nested guest's iframe then sits on top of, and
/// those are not this frame's to offer.
fn candidates_in(overlay: &Rc<RefCell<Overlay>>) -> Vec<Element> {
    let Some(win) = window() else {
        return Vec::new();
    };
    let Some(document) = win.document() else {
        return Vec::new();
    };
    let Ok(list) = document.query_selector_all("tonk-display") else {
        return Vec::new();
    };
    let width = win
        .inner_width()
        .ok()
        .and_then(|v| v.as_f64())
        .unwrap_or(0.0);
    let height = win
        .inner_height()
        .ok()
        .and_then(|v| v.as_f64())
        .unwrap_or(0.0);
    let host = overlay.borrow().host.clone();
    let mut out = Vec::new();
    for index in 0..list.length() {
        if out.len() >= CANDIDATE_CAP {
            break;
        }
        let Some(display) = list
            .item(index)
            .and_then(|node| node.dyn_into::<Element>().ok())
        else {
            continue;
        };
        let rect = display.get_bounding_client_rect();
        if rect.width() < CANDIDATE_MIN || rect.height() < CANDIDATE_MIN {
            continue;
        }
        let left = rect.left().max(0.0);
        let top = rect.top().max(0.0);
        let right = rect.right().min(width);
        let bottom = rect.bottom().min(height);
        if right <= left || bottom <= top {
            continue;
        }
        let (x, y) = ((left + right) / 2.0, (top + bottom) / 2.0);
        // Visible here means the point is this document's own content.
        // An iframe at the centre is another frame's content even when
        // the iframe sits inside this display — the bar's frame wraps
        // the space it hosts, and what you see there is the space.
        let topmost = topmost_at(&document, &host, x, y);
        if topmost.is_some_and(|element| {
            display.contains(Some(element.as_ref()))
                && !element.tag_name().eq_ignore_ascii_case("iframe")
        }) {
            out.push(display);
        }
    }
    out
}

/// The topmost page element at a point, looking through the overlay.
fn topmost_at(document: &Document, host: &Element, x: f64, y: f64) -> Option<Element> {
    let stack = document.elements_from_point(x as f32, y as f32);
    for index in 0..stack.length() {
        let Ok(element) = stack.get(index).dyn_into::<Element>() else {
            continue;
        };
        if element.is_same_node(Some(host.as_ref())) {
            continue;
        }
        return Some(element);
    }
    None
}

/// What a candidate's tag says: the model it renders, and the facet if
/// the display names one.
fn tag_text(display: &Element) -> String {
    let model = display
        .get_attribute("model")
        .filter(|model| !model.is_empty())
        .unwrap_or_else(|| "tonk-display".to_owned());
    match display
        .get_attribute("view")
        .filter(|view| !view.is_empty())
    {
        Some(view) => format!("{model} \u{00b7} {view}"),
        None => model,
    }
}

/// Draw the pick: an outline and a tag per candidate, and the pill.
fn paint_picks(overlay: &Rc<RefCell<Overlay>>) {
    if !overlay.borrow().machine.is_picking() {
        let mut state = overlay.borrow_mut();
        hide(&state.pill);
        state.drop_candidates();
        return;
    }
    let found = candidates_in(overlay);

    let unchanged = {
        let state = overlay.borrow();
        state.candidates.len() == found.len()
            && state
                .candidates
                .iter()
                .zip(&found)
                .all(|(candidate, display)| candidate.display.is_same_node(Some(display.as_ref())))
    };
    if !unchanged {
        let Some(document) = window().and_then(|w| w.document()) else {
            return;
        };
        let mut state = overlay.borrow_mut();
        state.drop_candidates();
        for (index, display) in found.into_iter().enumerate() {
            let (Some(outline), Some(tag)) = (
                element(&document, "div", "cand"),
                element(&document, "button", "tag"),
            ) else {
                continue;
            };
            tag.set_text_content(Some(&tag_text(&display)));
            let _ = tag.set_attribute("data-candidate", &index.to_string());
            let _ = tag.set_attribute("title", "inspect this display");
            let _ = state.picks.append_child(&outline);
            let _ = state.picks.append_child(&tag);
            state.candidates.push(Candidate {
                display,
                outline,
                tag,
            });
        }
    }

    let state = overlay.borrow();
    let _ = state.pill.set_attribute("style", "display:flex");
    // Tags that would land on one another are pushed down, the way the
    // slot badges are; a dense page still reads.
    let mut placed: Vec<(f64, f64, f64)> = Vec::new();
    for candidate in &state.candidates {
        let rect = candidate.display.get_bounding_client_rect();
        let _ = candidate.outline.set_attribute(
            "style",
            &format!(
                "display:block;left:{}px;top:{}px;width:{}px;height:{}px",
                rect.left(),
                rect.top(),
                rect.width(),
                rect.height()
            ),
        );
        let left = rect.left().max(0.0);
        let width = tag_text(&candidate.display).chars().count() as f64 * BADGE_CHAR + 14.0;
        let mut top = rect.top().max(0.0);
        while placed.iter().any(|(other_left, other_top, other_right)| {
            (top - other_top).abs() < TAG_HEIGHT
                && left < *other_right
                && left + width > *other_left
        }) {
            top += TAG_HEIGHT + 1.0;
        }
        placed.push((left, top, left + width));
        let _ = candidate
            .tag
            .set_attribute("style", &format!("display:block;left:{left}px;top:{top}px"));
    }
}

/// Draw the selector: under the pointer while torn, parked on the
/// outline's corner otherwise.
///
/// A 36 circle with one square corner, and the corner is the hotspot —
/// the way a pointer's tip is. Parked it reads as something to take;
/// torn it reads as something aimed.
fn paint_selector(overlay: &Rc<RefCell<Overlay>>) {
    let state = overlay.borrow();
    let Some(highlighted) = state.machine.highlighted() else {
        hide(&state.drop);
        return;
    };
    let position = match state.tearing {
        // The hotspot is the top-left corner, so the teardrop hangs
        // down and right of the point it names.
        Some((x, y)) => Some((x, y)),
        None => state.element(highlighted).map(|element| {
            let rect = element.get_bounding_client_rect();
            (rect.right() - SELECTOR, rect.top())
        }),
    };
    let Some((left, top)) = position else {
        hide(&state.drop);
        return;
    };
    let _ = state.drop.set_attribute(
        "class",
        if state.tearing.is_some() {
            "drop out"
        } else {
            "drop"
        },
    );
    let _ = state
        .drop
        .set_attribute("style", &format!("display:block;left:{left}px;top:{top}px"));
}

fn paint_observation(overlay: &Rc<RefCell<Overlay>>, target: TargetId) {
    let host = {
        let state = overlay.borrow();
        state.element(target).cloned()
    };
    let Some(host) = host else {
        return;
    };

    let stale = {
        let state = overlay.borrow();
        state.age >= RESNAPSHOT_FRAMES
            || state
                .painted
                .as_ref()
                .is_none_or(|painted| painted.target != target)
    };

    if stale {
        rebuild(overlay, target, &host);
    } else {
        overlay.borrow_mut().age += 1;
    }

    reposition(overlay);
    draw_panel(overlay);
    flash_changes(overlay);
    bounce_dispatches(overlay);
}

/// Show the panel for whichever subject the pointer is nearest.
fn draw_panel(overlay: &Rc<RefCell<Overlay>>) {
    let Some(document) = window().and_then(|w| w.document()) else {
        return;
    };
    let mut state = overlay.borrow_mut();
    let hovered = state.hovered_subject.clone();
    let Some(painted) = state.painted.take() else {
        return;
    };
    let subject = default_subject(&painted.snapshot, hovered.as_deref()).map(str::to_owned);
    let display = state.element(painted.target).cloned();
    let position = panel_position(&state, display.as_ref());
    let commands: Vec<Command> = painted
        .commands
        .iter()
        .filter_map(|marker| marker.command.clone())
        .collect();
    state.panel.show(
        &document,
        &painted.snapshot,
        &painted.signature,
        subject.as_deref(),
        &commands,
        painted.timeline,
        painted.truncated,
        &position,
    );
    state.painted = Some(painted);
}

/// Re-ask the display and its renderer what is there, and rebuild the
/// markers if the set has actually changed shape.
fn rebuild(overlay: &Rc<RefCell<Overlay>>, target: TargetId, host: &Element) {
    let slots = registry::slots_under(host);
    let commands = registry::commands_under(host);
    let signature = signature(&slots, &commands);
    // The display reports the concept half and the renderer the slot
    // half; the panel needs them as one value, so they are joined
    // here rather than either side reaching across.
    let mut snapshot = registry::display_facts(host).unwrap_or_default();
    snapshot.slots = slots.iter().map(|(slot, _)| slot.clone()).collect();
    let snapshot_timeline = snapshot.timeline;

    {
        let mut state = overlay.borrow_mut();
        state.age = 0;
        if state
            .painted
            .as_ref()
            .is_some_and(|painted| painted.target == target && painted.signature == signature)
        {
            return;
        }
    }

    let Some(document) = window().and_then(|w| w.document()) else {
        return;
    };
    let layer = overlay.borrow().marks.clone();

    let mut budget = MARKER_CAP;
    let mut slot_markers = Vec::new();
    for (slot, node) in slots {
        if budget == 0 {
            break;
        }
        let Some(node) = node else {
            continue;
        };
        let style = match slot.kind {
            SlotKind::Text => MarkerStyle::Text,
            SlotKind::Attribute { .. } => MarkerStyle::Property,
        };
        let classes = format!("mark slot {}", origin_class(slot.origin));
        if let Some(marker) = build_marker(
            &document,
            &layer,
            &classes,
            slot.badge(),
            node,
            style,
            slot.fields.clone(),
            None,
        ) {
            slot_markers.push(marker);
            budget -= 1;
        }
    }

    let mut command_markers = Vec::new();
    for (command, element) in commands {
        if budget == 0 {
            break;
        }
        let classes = if command.is_live() {
            "mark command".to_owned()
        } else {
            "mark command inert".to_owned()
        };
        if let Some(marker) = build_marker(
            &document,
            &layer,
            &classes,
            command.label(),
            element.clone().into(),
            MarkerStyle::Interaction,
            vec![command.command.clone()],
            Some(command.clone()),
        ) {
            command_markers.push(marker);
            budget -= 1;
        }
    }

    let truncated = budget == 0;
    let mut state = overlay.borrow_mut();
    state.drop_painted();
    state.painted = Some(Painted {
        target,
        snapshot,
        truncated,
        timeline: snapshot_timeline,
        slots: slot_markers,
        commands: command_markers,
        signature,
    });
}

#[allow(clippy::too_many_arguments)]
fn build_marker(
    document: &Document,
    layer: &Element,
    classes: &str,
    label: String,
    anchor: Node,
    style: MarkerStyle,
    keys: Vec<String>,
    command: Option<Command>,
) -> Option<Marker> {
    let mark = element(document, "div", classes)?;
    let badge = element(document, "div", &classes.replace("mark", "badge"))?;
    badge.set_text_content(Some(&label));
    let leader = element(document, "div", &classes.replace("mark", "leader"))?;
    let _ = layer.append_child(&mark);
    let _ = layer.append_child(&leader);
    let _ = layer.append_child(&badge);
    Some(Marker {
        mark,
        badge,
        leader,
        anchor,
        style,
        label,
        keys,
        command,
    })
}

/// A fingerprint of what is being shown: enough to notice a row
/// appearing, a binding changing shape, or the display swapping
/// template.
fn signature(slots: &[(Slot, Option<Node>)], commands: &[(Command, Element)]) -> String {
    let mut out = String::new();
    for (slot, _) in slots {
        out.push_str(&slot.label());
        out.push('\u{1f}');
    }
    out.push('\u{1e}');
    for (command, _) in commands {
        out.push_str(&command.label());
        out.push('\u{1f}');
    }
    out
}

/// Place every marker on its anchor's current geometry, then lay the
/// badges out so they do not sit on top of each other.
fn reposition(overlay: &Rc<RefCell<Overlay>>) {
    let state = overlay.borrow();
    let Some(painted) = state.painted.as_ref() else {
        return;
    };
    // Badges already placed this frame, as (left, top, right). A new
    // badge that would overlap one is pushed below it and joined to
    // its anchor by a leader.
    let markers: Vec<&Marker> = painted
        .slots
        .iter()
        .chain(painted.commands.iter())
        .collect();
    let placements: Vec<Placement> = markers
        .iter()
        .map(|marker| place(&marker.anchor, &marker.style))
        .collect();

    // Exactly one marker gets a label from the pointer: the smallest
    // one under it. Labelling everything at once was the reported
    // symptom — a page of overlapping badges, unreadable and hiding
    // the thing they name. Figma does not label the canvas either.
    let (x, y) = state.pointer;
    let rested = placements
        .iter()
        .enumerate()
        .filter(|(_, placement)| placement.contains(x, y))
        .min_by(|(_, a), (_, b)| {
            a.area()
                .partial_cmp(&b.area())
                .unwrap_or(std::cmp::Ordering::Equal)
        })
        .map(|(index, _)| index);

    let mut placed: Vec<(f64, f64, f64)> = Vec::new();
    for (index, marker) in markers.iter().enumerate() {
        let placement = &placements[index];
        apply_mark(marker, placement);
        let focused = state
            .focus
            .as_deref()
            .is_some_and(|focus| marker.keys.iter().any(|key| key == focus));
        if focused || rested == Some(index) {
            apply_badge(marker, placement, &mut placed);
        } else {
            hide(&marker.badge);
            hide(&marker.leader);
        }
        apply_focus(marker, state.focus.as_deref());
    }
}

/// While a panel row is under the pointer, the slots it names come
/// forward and everything else recedes. This is the other half of the
/// panel: a row says which fields exist, and the page says where they
/// went.
fn apply_focus(marker: &Marker, focus: Option<&str>) {
    let state = match focus {
        None => "",
        Some(focus) if marker.keys.iter().any(|key| key == focus) => "on",
        Some(_) => "off",
    };
    let _ = marker.mark.set_attribute("data-focus", state);
    let _ = marker.badge.set_attribute("data-focus", state);
    let _ = marker.leader.set_attribute("data-focus", state);
}

fn apply_mark(marker: &Marker, placement: &Placement) {
    match *placement {
        Placement::Extent {
            left,
            top,
            width,
            height,
        } => {
            let _ = marker.mark.set_attribute(
                "style",
                &format!(
                    "display:block;left:{left}px;top:{top}px;width:{width}px;height:{height}px"
                ),
            );
            let _ = marker.mark.set_attribute("data-shape", "extent");
        }
        Placement::Point { left, top, height } => {
            let _ = marker.mark.set_attribute(
                "style",
                &format!("display:block;left:{left}px;top:{top}px;width:2px;height:{height}px"),
            );
            let _ = marker.mark.set_attribute("data-shape", "point");
        }
        Placement::Edge { left, top, width } => {
            let _ = marker.mark.set_attribute(
                "style",
                &format!("display:block;left:{left}px;top:{top}px;width:{width}px;height:2px"),
            );
            let _ = marker.mark.set_attribute("data-shape", "edge");
        }
        Placement::Offscreen => {
            hide(&marker.mark);
            hide(&marker.badge);
            hide(&marker.leader);
        }
    }
}

fn apply_badge(marker: &Marker, placement: &Placement, placed: &mut Vec<(f64, f64, f64)>) {
    let Some((anchor_left, anchor_top)) = placement.anchor() else {
        return;
    };
    let width = marker.label.chars().count() as f64 * BADGE_CHAR + BADGE_PADDING;
    // Above the anchor by default, which is where a label reads
    // without covering the thing it names.
    let mut top = anchor_top - BADGE_HEIGHT - 1.0;
    if top < 0.0 {
        top = anchor_top + 1.0;
    }
    let right = anchor_left + width;
    while placed.iter().any(|(other_left, other_top, other_right)| {
        (top - other_top).abs() < BADGE_HEIGHT && anchor_left < *other_right && right > *other_left
    }) {
        top += BADGE_HEIGHT + 1.0;
    }
    placed.push((anchor_left, top, right));

    let _ = marker.badge.set_attribute(
        "style",
        &format!("display:block;left:{anchor_left}px;top:{top}px"),
    );

    // A badge that stayed put needs no leader; one that was pushed
    // down gets a dashed line back to what it names.
    let settled = top + BADGE_HEIGHT + 1.0;
    if (settled - anchor_top).abs() < 1.5 {
        hide(&marker.leader);
        return;
    }
    let (line_top, line_height) = if top > anchor_top {
        (anchor_top, top - anchor_top)
    } else {
        (settled, anchor_top - settled)
    };
    let _ = marker.leader.set_attribute(
        "style",
        &format!("display:block;left:{anchor_left}px;top:{line_top}px;height:{line_height}px"),
    );
}

/// Decide where a marker goes from what its anchor currently measures.
fn place(anchor: &Node, style: &MarkerStyle) -> Placement {
    match style {
        MarkerStyle::Interaction => match anchor.dyn_ref::<Element>() {
            Some(element) => from_rect(&element.get_bounding_client_rect())
                .map(|(left, top, width, height)| Placement::Extent {
                    left,
                    top,
                    width,
                    height,
                })
                .unwrap_or(Placement::Offscreen),
            None => Placement::Offscreen,
        },
        // The element is where the value went, but the element is not
        // the value — so tick its edge rather than filling it, which
        // would read as "this whole region is the value".
        MarkerStyle::Property => match anchor.dyn_ref::<Element>() {
            Some(element) => from_rect(&element.get_bounding_client_rect())
                .map(|(left, top, width, _)| Placement::Edge { left, top, width })
                .unwrap_or(Placement::Offscreen),
            None => Placement::Offscreen,
        },
        MarkerStyle::Text => match text_extent(anchor) {
            Some((left, top, width, height)) => Placement::Extent {
                left,
                top,
                width,
                height,
            },
            // No glyphs: the value is empty, which is the case an
            // author most wants to see. Point at where it would be.
            None => caret(anchor)
                .map(|(left, top, height)| Placement::Point { left, top, height })
                .unwrap_or(Placement::Offscreen),
        },
    }
}

/// The box a text node's glyphs occupy, or `None` when it has none.
fn text_extent(node: &Node) -> Option<(f64, f64, f64, f64)> {
    let range = Range::new().ok()?;
    range.select_node_contents(node).ok()?;
    from_rect(&range.get_bounding_client_rect())
}

/// Where an empty text node's value would appear.
///
/// The caret position is the trailing edge of whatever precedes it,
/// else the leading edge of whatever follows, else the parent's
/// content corner. `<p>Hello {name}</p>` with `name` absent therefore
/// ticks immediately after `Hello `, which is the answer a reader
/// wants: not "this is missing somewhere" but "it would be here".
fn caret(node: &Node) -> Option<(f64, f64, f64)> {
    if let Some(previous) = node.previous_sibling()
        && let Some((left, top, width, height)) = extent_of(&previous)
    {
        return Some((left + width, top, height));
    }
    if let Some(next) = node.next_sibling()
        && let Some((left, top, _, height)) = extent_of(&next)
    {
        return Some((left, top, height));
    }
    let parent = node.parent_element()?;
    let (left, top, _, height) = from_rect(&parent.get_bounding_client_rect())?;
    Some((left, top, height.min(16.0)))
}

/// The box any node occupies — element rect or text range.
fn extent_of(node: &Node) -> Option<(f64, f64, f64, f64)> {
    match node.dyn_ref::<Element>() {
        Some(element) => from_rect(&element.get_bounding_client_rect()),
        None => text_extent(node),
    }
}

/// A rect, unless it is degenerate.
fn from_rect(rect: &web_sys::DomRect) -> Option<(f64, f64, f64, f64)> {
    if rect.width() <= 0.0 && rect.height() <= 0.0 {
        return None;
    }
    Some((rect.left(), rect.top(), rect.width(), rect.height()))
}

/// Drain the renderer's change queue and flash where each write
/// landed. A flash is its own transient element rather than a class on
/// the marker, so a value that changes twice in quick succession shows
/// twice instead of restarting one animation.
fn flash_changes(overlay: &Rc<RefCell<Overlay>>) {
    for node in registry::drain_changes() {
        let placement = extent_of(&node)
            .or_else(|| caret(&node).map(|(left, top, height)| (left, top, 2.0, height)));
        if let Some((left, top, width, height)) = placement {
            transient(overlay, "flash", left, top, width.max(2.0), height);
        }
    }
}

/// Drain the dispatch queue and bounce the element that posted.
fn bounce_dispatches(overlay: &Rc<RefCell<Overlay>>) {
    for (element, _command) in registry::drain_dispatches() {
        if let Some((left, top, width, height)) = from_rect(&element.get_bounding_client_rect()) {
            transient(overlay, "bounce", left, top, width, height);
        }
    }
}

/// Drop a self-retiring marker on the layer.
fn transient(overlay: &Rc<RefCell<Overlay>>, class: &str, left: f64, top: f64, w: f64, h: f64) {
    let Some(win) = window() else {
        return;
    };
    let Some(document) = win.document() else {
        return;
    };
    let Some(marker) = element(&document, "div", class) else {
        return;
    };
    let _ = marker.set_attribute(
        "style",
        &format!("left:{left}px;top:{top}px;width:{w}px;height:{h}px"),
    );
    let _ = overlay.borrow().marks.append_child(&marker);
    let doomed = marker.clone();
    let retire = Closure::once_into_js(move || {
        doomed.remove();
    });
    let _ =
        win.set_timeout_with_callback_and_timeout_and_arguments_0(retire.unchecked_ref(), FLASH_MS);
}

fn origin_class(origin: Origin) -> &'static str {
    match origin {
        Origin::Concept => "from-concept",
        Origin::Subject => "from-subject",
        Origin::Host => "from-host",
        Origin::Key => "from-key",
    }
}

/// Everything the overlay draws. Scoped by the shadow root, so page
/// styles cannot reach it and it cannot reach the page.
///
/// Colour is the app's Bauhaus palette, carrying its role logic onto
/// what a marker means rather than inventing a second scheme:
///
/// - a concept field is an **attribute**, so it takes the triangle,
///   the same yellow the tree gives attributes and the editor gives
///   keys;
/// - `{this}` is an **entity**, so it takes the circle;
/// - a `{dom.host/*}` value comes from the page rather than the
///   branch, so it takes the neutral closure — it is ground, not
///   figure;
/// - an iteration key is a **value**, so it takes the square;
/// - a command **changes state**, which is exactly what the palette
///   reserves the alarm for.
///
/// Read through `--tonk-*` with literal fallbacks, as other elements
/// does: the overlay lives in a shadow root inside a guest and cannot
/// assume the sheet defining them was injected there. Corners are
/// square, per `--tonk-code-radius: 0`.
const CSS: &str = "\
:host { position: fixed; inset: 0; pointer-events: none; z-index: 2147483000;
        /* It stands after the page's content, and is as large: a click into the
           empty part of an editor would put the caret here. */
        user-select: none; -webkit-user-select: none; }
.layer { position: fixed; inset: 0; pointer-events: none;
         font: 11px/1.2 ui-monospace, SFMono-Regular, Menlo, monospace; }
.marks { position: fixed; inset: 0; pointer-events: none; z-index: 1; }
.shield { position: fixed; display: none; z-index: 2; pointer-events: auto; cursor: pointer;
          background: transparent; }
.shield:hover { background: color-mix(in srgb, var(--tonk-circle, #3d6da8) 8%, transparent); }
.outline { position: fixed; display: none; z-index: 3; pointer-events: none;
           box-sizing: border-box; border: 1px solid var(--tonk-circle, #3d6da8);
           background: color-mix(in srgb, var(--tonk-circle, #3d6da8) 5%, transparent);
           border-radius: 0; }
.outline.pinned { border-color: var(--tonk-triangle, #c89a2b); border-width: 2px; }
.pin { position: fixed; display: none; z-index: 4; pointer-events: auto; cursor: pointer;
       height: 20px; padding: 0 10px; font: inherit; line-height: 20px; color: #17171a;
       background: var(--tonk-circle, #3d6da8); border: 0; border-radius: 0; }
.pin:hover { filter: brightness(1.15); }
.pin.pinned { background: var(--tonk-triangle, #c89a2b); }
/* Picking: every display a reader could mean, outlined and named. The
   tags are the suggestions, placed on the things they name. */
.picks { position: fixed; inset: 0; pointer-events: none; z-index: 3; }
.cand { position: fixed; display: none; box-sizing: border-box; pointer-events: none;
        border: 1px dashed color-mix(in srgb, var(--tonk-circle, #3d6da8) 70%, transparent); }
.tag { position: fixed; display: none; pointer-events: auto; cursor: pointer; height: 17px;
       padding: 0 7px; font: inherit; line-height: 17px; white-space: nowrap; color: #17171a;
       background: var(--tonk-circle, #3d6da8); border: 0; border-radius: 0; }
.tag:hover { background: var(--tonk-triangle, #c89a2b); }
.pill { position: fixed; display: none; z-index: 6; left: 50%; bottom: 16px;
        transform: translateX(-50%); align-items: center; gap: 12px; pointer-events: auto;
        padding: 6px 6px 6px 14px; color: #e6e3de; background: #17171a;
        border: 1px solid #2c2a27; box-shadow: 0 8px 26px rgba(0,0,0,.45); }
.pill-stop { min-height: 24px; padding: 3px 12px; font: inherit; cursor: pointer;
             color: #17171a; background: var(--tonk-triangle, #c89a2b); border: 0;
             border-radius: 0; }
/* The selector: a 36 circle with one square corner, and the corner is
   the hotspot — the way a pointer's tip is. */
.drop { position: fixed; display: none; z-index: 6; pointer-events: auto; cursor: grab;
        width: 36px; height: 36px; background: var(--tonk-square, #b94a3d);
        border-radius: 0 18px 18px 18px; }
.drop::after { content: ''; position: absolute; left: 11px; top: 11px; width: 14px;
               height: 14px; border-radius: 50%; background: #17171a; }
.drop.out { cursor: grabbing; box-shadow: 0 6px 18px rgba(0,0,0,.45); }
/* What a selector is aiming at, and what it stuck to. The chrome
   marks; the page draws — this is the page drawing. */
:host-context([data-fabb-aim]) { }

.mark { position: fixed; display: none; box-sizing: border-box; border-radius: 0; }
.mark[data-shape=extent] { border: 1px solid var(--ink); background: var(--wash); }
.mark[data-shape=point] { background: var(--ink); }
.mark[data-shape=edge] { background: var(--ink); }
.badge { position: fixed; display: none; height: 14px; line-height: 14px; padding: 0 4px;
         white-space: nowrap; color: #17171a; background: var(--ink); border-radius: 0; }
.leader { position: fixed; display: none; width: 0; border-left: 1px dashed var(--ink); }
.from-concept { --ink: var(--tonk-triangle, #c89a2b);
                --wash: color-mix(in srgb, #c89a2b 12%, transparent); }
.from-subject { --ink: var(--tonk-circle, #3d6da8);
                --wash: color-mix(in srgb, #3d6da8 12%, transparent); }
.from-host    { --ink: var(--tonk-closure, #7a7268);
                --wash: color-mix(in srgb, #7a7268 12%, transparent); }
.from-key     { --ink: var(--tonk-square, #b94a3d);
                --wash: color-mix(in srgb, #b94a3d 12%, transparent); }
.command      { --ink: var(--tonk-alarm, #a8302a);
                --wash: color-mix(in srgb, #a8302a 8%, transparent); }
.mark.command[data-shape=extent] { border-style: dashed; }
.mark.command::after { content: ''; position: absolute; right: -3px; top: -3px;
                       width: 7px; height: 7px; background: var(--ink); }
.mark.command.inert[data-shape=extent] { border-style: dotted; border-width: 2px; }
.flash { position: fixed; box-sizing: border-box;
         border: 2px solid var(--tonk-triangle, #c89a2b);
         background: color-mix(in srgb, #c89a2b 28%, transparent);
         animation: tonk-introspect-flash 700ms ease-out forwards; }
.bounce { position: fixed; box-sizing: border-box;
          border: 2px solid var(--tonk-alarm, #a8302a);
          background: color-mix(in srgb, #a8302a 22%, transparent);
          animation: tonk-introspect-bounce 700ms cubic-bezier(.2,.9,.3,1) forwards; }
@keyframes tonk-introspect-flash {
  from { opacity: 1; transform: scale(1.06); }
  to   { opacity: 0; transform: scale(1); }
}
@keyframes tonk-introspect-bounce {
  0%   { opacity: 1; transform: scale(1); }
  35%  { opacity: 1; transform: scale(1.09); }
  to   { opacity: 0; transform: scale(1); }
}
[data-focus=off] { opacity: .18; }
.mark[data-focus=on] { outline: 1px solid #e6e3de; outline-offset: 1px; }
.badge[data-focus=on] { box-shadow: 0 0 0 1px #e6e3de; }
";
