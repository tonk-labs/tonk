//! A view the worker keeps, as it stands on this page.
//!
//! The worker draws it and says what draws it as the operations of
//! `dialog_html::wire`; dialog's own applier puts them here. [`Page`] is that
//! applier with the root it draws under and how far it is, and [`Events`]
//! what the view's handlers send back, one at a time and each from where the
//! answer to the one before left the page.
//!
//! An event is of the telling it was fired under, however long it waited. One
//! that is sent in a later telling says so (`waited`), and the worker takes it
//! by the command it posts and never by its number, so an edit made while a browser had stopped the worker is saved by
//! the next. None is sent again that may have been done.

use std::cell::RefCell;
use std::collections::{HashSet, VecDeque};
use std::rc::Rc;

use dialog_html::wire::APPLIER;
use js_sys::{Array, Function, Object, Promise, Reflect};
use tonk_host::error::{ErrorDetail, ErrorKind};
use wasm_bindgen::{JsCast, JsValue, closure::Closure};
use web_sys::{Document, Element};

use crate::saving::Saving;

/// What an applier is mounted on: dialog's module, evaluated, and a root that
/// is the page's but for one thing. An element that reads which branch it is
/// of from its `with` is given that before it is anywhere, since it asks as
/// soon as it stands in the page. A view that writes a `with` of its own
/// still does.
const MOUNT: &str = r#"
return (root, routed, context, fire) => {
  const document = root.ownerDocument;
  const made = (element) => {
    if (context && routed.includes(element.localName)) element.setAttribute("with", context);
    return element;
  };
  return mount({
    tagName: root.tagName,
    ownerDocument: {
      get activeElement() { return document.activeElement; },
      createElement: (tag) => made(document.createElement(tag)),
      createElementNS: (space, tag) => document.createElementNS(space, tag),
      createTextNode: (text) => document.createTextNode(text),
      createDocumentFragment: () => document.createDocumentFragment(),
    },
    get childNodes() { return root.childNodes; },
    replaceChildren: () => root.replaceChildren(),
    insertBefore: (node, next) => root.insertBefore(node, next),
  }, fire);
};"#;

/// The elements that ask for something of the branch their `with` names.
const ROUTED: [&str; 7] = [
    "tonk-display",
    "tonk-inspector",
    "tonk-notebook",
    "tonk-upload",
    "ui-sync-status",
    "blob-media",
    "task-console",
];

thread_local! {
    static MOUNTS: RefCell<Option<Function>> = const { RefCell::new(None) };
}

fn thrown(error: JsValue) -> ErrorDetail {
    let message = error
        .dyn_ref::<js_sys::Error>()
        .map(|error| String::from(error.message()))
        .unwrap_or_else(|| format!("{error:?}"));
    ErrorDetail::new(ErrorKind::Parse, message)
}

/// The applier's `mount`, evaluated once for this document.
fn mounts() -> Result<Function, ErrorDetail> {
    if let Some(mounts) = MOUNTS.with(|held| held.borrow().clone()) {
        return Ok(mounts);
    }
    let module = APPLIER.replace("\nexport ", "\n");
    let mounts: Function = Function::new_no_args(&format!("{module}\n{MOUNT}"))
        .call0(&JsValue::UNDEFINED)
        .map_err(thrown)?
        .unchecked_into();
    MOUNTS.with(|held| *held.borrow_mut() = Some(mounts.clone()));
    Ok(mounts)
}

/// Where a page is in what a view was said as: which telling, and how many
/// of its operations are applied.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Place {
    /// The telling, a new one each time the worker starts over.
    pub nonce: String,
    /// How many of its operations are applied.
    pub after: usize,
}

/// What the applier calls with an event it read, and whether that says
/// anything the person entered, a text or a tick; and the event itself.
type Fire = dyn FnMut(JsValue, bool, JsValue) -> Promise;

/// A view as it stands on this page.
pub struct Page {
    /// What the view is drawn under.
    pub root: Element,
    /// Where it is.
    pub place: Place,
    applier: Object,
    /// The telling an event is of: the one that stands as it fires.
    telling: Rc<RefCell<String>>,
    _fire: Closure<Fire>,
}

impl Page {
    /// Draw `ops`, the first of the telling `nonce`, under `root`, which
    /// stands nowhere yet: nothing drawn asks for anything until it does.
    /// `context` is the branch its elements are of, where that isn't the
    /// page's own.
    pub fn draw(
        root: Element,
        nonce: String,
        ops: &Array,
        context: Option<&str>,
        events: &Events,
    ) -> Result<Page, ErrorDetail> {
        let telling = Rc::new(RefCell::new(nonce.clone()));
        let fire = {
            let (events, telling) = (events.clone(), telling.clone());
            Closure::wrap(Box::new(move |fired, entered, event| {
                events.fired(&telling.borrow(), fired, entered, &event)
            }) as Box<Fire>)
        };
        let routed: Array = ROUTED.iter().map(|tag| JsValue::from_str(tag)).collect();
        let context = context.map_or(JsValue::NULL, JsValue::from_str);
        let arguments = Array::of4(&root, &routed, &context, fire.as_ref());
        let applier = mounts()?
            .apply(&JsValue::UNDEFINED, &arguments)
            .map_err(thrown)?;
        let mut page = Page {
            root,
            place: Place { nonce, after: 0 },
            applier: applier.unchecked_into(),
            telling,
            _fire: fire,
        };
        page.apply(ops)?;
        Ok(page)
    }

    /// The worker says anew what it says of this same view: `ops` are the
    /// first of the telling `nonce`. The applier keeps what they leave as it
    /// is, someone's typing in it included.
    pub fn retell(&mut self, nonce: String, ops: &Array) -> Result<(), ErrorDetail> {
        *self.telling.borrow_mut() = nonce.clone();
        self.place = Place { nonce, after: 0 };
        self.apply(ops)
    }

    /// Apply what follows. An error leaves the page as no telling says it is:
    /// the view is to be asked for again.
    pub fn apply(&mut self, ops: &Array) -> Result<(), ErrorDetail> {
        let apply: Function = Reflect::get(&self.applier, &"apply".into())
            .map_err(thrown)?
            .unchecked_into();
        apply.call1(&self.applier, ops).map_err(thrown)?;
        self.place.after += ops.length() as usize;
        Ok(())
    }

    /// Whether it draws nothing. The watch of an element's definition, which
    /// is parked beside the first element that asked for it, isn't drawn.
    pub fn is_empty(&self) -> bool {
        let watches = self.root.query_selector_all(":scope > tonk-element-watch");
        let watches = watches.map_or(0, |watches| watches.length());
        self.root.child_nodes().length() == watches
    }
}

/// Whether `ops`, the first of a telling, draw nothing.
pub fn draws_nothing(ops: &Array) -> bool {
    let places = |op: JsValue| {
        let place = Reflect::get(&op, &"Place".into()).unwrap_or(JsValue::UNDEFINED);
        place.is_object()
    };
    !ops.iter().any(places)
}

/// The element a view is drawn under, which the styles name.
pub fn root(document: &Document) -> Result<Element, ErrorDetail> {
    document.create_element("tonk-view").map_err(thrown)
}

/// What a worker that keeps a view no more draws it by. It may have been
/// stopped, and the page gone before the next one could draw it anything.
#[derive(Clone, Default)]
pub struct Drawn {
    /// What the view was asked for with.
    pub asked: JsValue,
    /// Where the tab was, for a view of what the tab shows; `undefined`
    /// otherwise.
    pub tab: JsValue,
}

/// An event that was read off the page.
#[derive(Clone)]
struct Fired {
    /// What no other event has: it may reach the worker twice, from the page
    /// and as what the page left, and is taken once.
    id: String,
    drawn: Drawn,
    nonce: String,
    fired: JsValue,
    /// What it posts, where it says nothing the person entered, as `move up`
    /// does: done twice, it is another thing.
    again: Option<String>,
    /// The worker said that it keeps no such view, and did nothing.
    returned: bool,
    from: Saving,
    settle: Function,
}

impl Fired {
    /// It, as the worker takes it, from a page at `place`.
    fn told(&self, place: &Place, withheld: bool) -> JsValue {
        let event = Object::new();
        let set = |name: &str, value: &JsValue| Reflect::set(&event, &name.into(), value);
        let _ = set("id", &self.id.as_str().into());
        for (name, value) in [("asked", &self.drawn.asked), ("tab", &self.drawn.tab)] {
            if !value.is_undefined() {
                let _ = set(name, value);
            }
        }
        let _ = set("nonce", &place.nonce.as_str().into());
        let _ = set("after", &(place.after as f64).into());
        if self.nonce != place.nonce {
            let _ = set("waited", &JsValue::TRUE);
        }
        let fired = if withheld {
            let fired = Object::assign(&Object::new(), self.fired.unchecked_ref());
            let _ = Reflect::delete_property(&fired, &"command".into());
            fired.into()
        } else {
            self.fired.clone()
        };
        let _ = set("fired", &fired);
        event.into()
    }

    /// Its answer was applied, or, not `done`, it was refused or may not have
    /// been done: the applier keeps what was typed then, and marks it.
    fn settle(&self, done: bool) {
        let settled = if done {
            JsValue::UNDEFINED
        } else {
            JsValue::FALSE
        };
        let _ = self.settle.call1(&JsValue::UNDEFINED, &settled);
        self.from.end(done);
    }
}

fn id() -> String {
    let part = || (js_sys::Math::random() * 2f64.powi(52)) as u64;
    format!("{:x}-{:x}", part(), part())
}

/// The event on its way, until it was answered and the page is where the
/// answer says.
struct Sent {
    event: Fired,
    /// It, as it was sent.
    told: JsValue,
    /// The telling the page showed as it was sent.
    shown: String,
    until: Option<Place>,
    refused: bool,
}

#[derive(Default)]
struct Queue {
    unsent: VecDeque<Fired>,
    sent: Option<Sent>,
    /// The telling the worker keeps no more: nothing is sent until another.
    gone: Option<String>,
    /// What was posted by events whose answer was lost, each with a telling
    /// that doesn't show whether it was done.
    lost: HashSet<(String, String)>,
}

/// One of the events a page that goes sends all at once.
pub struct Leaving {
    /// The event, as the worker takes it.
    pub event: JsValue,
    fired: Fired,
}

impl Leaving {
    /// It was answered that it is `done`, or not.
    pub fn answered(&self, done: bool) {
        self.fired.settle(done);
    }
}

/// What a drawn view's handlers send.
#[derive(Clone)]
pub struct Events {
    queue: Rc<RefCell<Queue>>,
    /// What an event that fires now is of.
    drawn: Rc<RefCell<Drawn>>,
    /// Told that the person did something.
    acted: Rc<dyn Fn()>,
    /// Sends the first in line: called whenever there may be one.
    send: Rc<dyn Fn()>,
}

impl Events {
    /// Events that `send` is told of, and `acted` as each fires: `send` takes the next with
    /// [`next`](Self::next), and says how it went with
    /// [`answered`](Self::answered), [`returned`](Self::returned),
    /// [`failed`](Self::failed) or [`dropped`](Self::dropped).
    pub fn new(acted: impl Fn() + 'static, send: impl Fn() + 'static) -> Events {
        Events {
            queue: Rc::default(),
            drawn: Rc::default(),
            acted: Rc::new(acted),
            send: Rc::new(send),
        }
    }

    /// The page draws `drawn` from here on. What waits is of what was drawn as
    /// it fired: the tab may have gone on meanwhile.
    pub fn draws(&self, drawn: Drawn) {
        *self.drawn.borrow_mut() = drawn;
    }

    /// What it draws is of the tab as `tab` from here on.
    pub fn tab_is(&self, tab: JsValue) {
        self.drawn.borrow_mut().tab = tab;
    }

    fn fired(&self, nonce: &str, fired: JsValue, entered: bool, event: &JsValue) -> Promise {
        let from = Saving::of(event);
        if from.waits() {
            return Promise::resolve(&JsValue::UNDEFINED);
        }
        from.begin();
        let command = Reflect::get(&fired, &"command".into());
        let command = command.ok().and_then(|command| command.as_string());
        let promise = Promise::new(&mut |settle, _| {
            self.queue.borrow_mut().unsent.push_back(Fired {
                id: id(),
                drawn: self.drawn.borrow().clone(),
                nonce: nonce.to_owned(),
                fired: fired.clone(),
                again: command.clone().filter(|_| !entered),
                returned: false,
                from: from.clone(),
                settle,
            });
        });
        (self.acted)();
        (self.send)();
        promise
    }

    /// The next event to send from a page at `place`, as the worker takes it,
    /// or none while one is on its way. One read off an earlier telling
    /// says that it waited.
    ///
    /// One that says nothing the person entered goes without what it posts
    /// where the same was sent and its answer lost: whoever does it again
    /// hasn't seen that it was done. A worker that draws another telling
    /// refuses it then, and the page shows how things are.
    pub fn next(&self, place: &Place) -> Option<JsValue> {
        let mut queue = self.queue.borrow_mut();
        if queue.sent.is_some() || queue.gone.as_ref() == Some(&place.nonce) {
            return None;
        }
        let event = queue.unsent.pop_front()?;
        let told = event.told(place, queue.withholds(&event));
        queue.sent = Some(Sent {
            event,
            told: told.clone(),
            shown: place.nonce.clone(),
            until: None,
            refused: false,
        });
        Some(told)
    }

    /// The event on its way, as it was sent, until it is answered: it may be
    /// lost on the way out of a page that goes.
    pub fn on_its_way(&self) -> Option<JsValue> {
        let queue = self.queue.borrow();
        let sent = queue.sent.as_ref().filter(|sent| sent.until.is_none())?;
        Some(sent.told.clone())
    }

    /// Whether the event `id` waits or is on its way: what becomes of it is
    /// said then.
    pub fn holds(&self, id: &str) -> bool {
        let queue = self.queue.borrow();
        let sent = queue.sent.iter().map(|sent| &sent.event);
        sent.chain(&queue.unsent).any(|fired| fired.id == id)
    }

    /// Every event that still waits, as [`leaving`](Self::leaving) sends it.
    pub fn unsent(&self, place: &Place) -> Vec<JsValue> {
        let queue = self.queue.borrow();
        let unsent = queue.unsent.iter();
        let told = unsent.map(|fired| fired.told(place, queue.withholds(fired)));
        told.collect()
    }

    /// Every event that still waits, for a page at `place` that goes and can't
    /// wait for an answer: each is sent now. None is left out for a later one of
    /// the same field: each may add something.
    pub fn leaving(&self, place: &Place) -> Vec<Leaving> {
        let mut queue = self.queue.borrow_mut();
        let unsent = std::mem::take(&mut queue.unsent);
        let leave = |fired: Fired| Leaving {
            event: fired.told(place, queue.withholds(&fired)),
            fired,
        };
        unsent.into_iter().map(leave).collect()
    }

    /// Where the page says what became of the event on its way, one of `host`'s.
    pub fn said_on(&self, host: &Element) -> Element {
        let queue = self.queue.borrow();
        let sent = queue.sent.as_ref();
        sent.map_or_else(|| host.clone(), |sent| sent.event.from.said_on(host))
    }

    /// The event on its way was answered: it is done, or `refused`, once the
    /// page is at `until`, or draws another telling.
    pub fn answered(&self, until: Place, refused: bool, at: Option<&Place>) {
        if let Some(sent) = &mut self.queue.borrow_mut().sent {
            sent.until = Some(until);
            sent.refused = refused;
        }
        self.moved(at);
    }

    /// The worker drew the view for the event on its way alone, and keeps it no
    /// more: what waits is for the telling that is asked for now.
    pub fn let_go(&self) {
        let mut queue = self.queue.borrow_mut();
        queue.gone = queue.sent.as_ref().map(|sent| sent.shown.clone());
    }

    /// The worker keeps no such view, so nothing was done: the event is first
    /// in line again, for the telling that is asked for now. Whether it is:
    /// one that came back before is let go.
    pub fn returned(&self) -> bool {
        let sent = {
            let mut queue = self.queue.borrow_mut();
            let Some(sent) = queue.sent.take() else {
                return true;
            };
            queue.gone = Some(sent.shown.clone());
            if !sent.event.returned {
                queue.unsent.push_front(Fired {
                    returned: true,
                    ..sent.event
                });
                return true;
            }
            sent
        };
        sent.event.settle(false);
        false
    }

    /// No answer came that says what became of the event on its way. It may
    /// have been done, so it isn't sent again.
    pub fn failed(&self) {
        let sent = {
            let mut queue = self.queue.borrow_mut();
            let Some(sent) = queue.sent.take() else {
                return;
            };
            if let Some(command) = &sent.event.again {
                for telling in [&sent.event.nonce, &sent.shown] {
                    queue.lost.insert((command.clone(), telling.clone()));
                }
            }
            sent
        };
        sent.event.settle(false);
        (self.send)();
    }

    /// The event on its way comes to nothing.
    pub fn dropped(&self) {
        self.moved(None);
    }

    /// The page is `at` a place now, or draws nothing.
    pub fn moved(&self, at: Option<&Place>) {
        let done = |sent: &Sent| match (at, &sent.until) {
            (None, _) => true,
            (Some(at), Some(until)) => at.nonce != until.nonce || at.after >= until.after,
            // Its answer says whether it was taken, over a new telling too.
            (Some(_), None) => false,
        };
        let sent = {
            let mut queue = self.queue.borrow_mut();
            if let Some(at) = at {
                if queue.unsent.is_empty() {
                    queue.lost.retain(|(_, telling)| *telling == at.nonce);
                }
                queue.gone.take_if(|gone| *gone != at.nonce);
            }
            queue.sent.take_if(|sent| done(sent))
        };
        if let Some(sent) = sent {
            sent.event.settle(!sent.refused);
        }
        if at.is_some() {
            (self.send)();
        }
    }
}

impl Queue {
    fn withholds(&self, event: &Fired) -> bool {
        let again = event.again.as_ref();
        again.is_some_and(|command| {
            let lost = (command.clone(), event.nonce.clone());
            self.lost.contains(&lost)
        })
    }
}
