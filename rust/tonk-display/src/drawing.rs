//! A view the worker keeps, as it stands on this page.
//!
//! The worker draws it and says what draws it as the operations of
//! `dialog_html::wire`; dialog's own applier puts them here. [`Page`] is that
//! applier with the root it draws under and how far it is, and [`Events`]
//! what the view's handlers send back, one at a time and each from where the
//! answer to the one before left the page.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;

use dialog_html::wire::APPLIER;
use js_sys::{Array, Function, Object, Promise, Reflect};
use tonk_host::error::{ErrorDetail, ErrorKind};
use wasm_bindgen::{JsCast, JsValue, closure::Closure};
use web_sys::{Document, Element};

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

/// A view as it stands on this page.
pub struct Page {
    /// What the view is drawn under.
    pub root: Element,
    /// Where it is.
    pub place: Place,
    applier: Object,
    /// The telling an event is of: the one that stands as it fires.
    telling: Rc<RefCell<String>>,
    _fire: Closure<dyn FnMut(JsValue) -> Promise>,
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
            Closure::wrap(
                Box::new(move |fired| events.fired(&telling.borrow(), fired))
                    as Box<dyn FnMut(JsValue) -> Promise>,
            )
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

    /// Whether it draws nothing.
    pub fn is_empty(&self) -> bool {
        self.root.first_child().is_none()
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

/// An event that was read off the page and not sent yet.
struct Unsent {
    nonce: String,
    fired: JsValue,
    settle: Function,
}

/// The event on its way, until it was answered and the page is where the
/// answer says.
struct Sent {
    nonce: String,
    until: Option<Place>,
    settle: Function,
}

#[derive(Default)]
struct Queue {
    unsent: VecDeque<Unsent>,
    sent: Option<Sent>,
}

/// What a drawn view's handlers send.
#[derive(Clone)]
pub struct Events {
    queue: Rc<RefCell<Queue>>,
    /// Sends the first in line: called whenever there may be one.
    send: Rc<dyn Fn()>,
}

impl Events {
    /// Events that `send` is told of: it takes the next with
    /// [`next`](Self::next), and says how it went with
    /// [`answered`](Self::answered) or [`dropped`](Self::dropped).
    pub fn new(send: impl Fn() + 'static) -> Events {
        Events {
            queue: Rc::default(),
            send: Rc::new(send),
        }
    }

    fn fired(&self, nonce: &str, fired: JsValue) -> Promise {
        let promise = Promise::new(&mut |settle, _| {
            self.queue.borrow_mut().unsent.push_back(Unsent {
                nonce: nonce.to_owned(),
                fired: fired.clone(),
                settle,
            });
        });
        (self.send)();
        promise
    }

    /// The next event to send from a page at `place`, as the worker takes it,
    /// or none while one is on its way. One read off an earlier telling names
    /// nothing in this one, and is let go.
    pub fn next(&self, place: &Place) -> Option<JsValue> {
        let mut queue = self.queue.borrow_mut();
        if queue.sent.is_some() {
            return None;
        }
        while let Some(unsent) = queue.unsent.pop_front() {
            if unsent.nonce != place.nonce {
                settle(&unsent.settle);
                continue;
            }
            let event = Object::new();
            let set = |name: &str, value: &JsValue| Reflect::set(&event, &name.into(), value);
            let _ = set("nonce", &place.nonce.as_str().into());
            let _ = set("after", &(place.after as f64).into());
            let _ = set("fired", &unsent.fired);
            queue.sent = Some(Sent {
                nonce: unsent.nonce,
                until: None,
                settle: unsent.settle,
            });
            return Some(event.into());
        }
        None
    }

    /// The event on its way was answered: it is done once the page is at
    /// `until`, or draws another telling.
    pub fn answered(&self, until: Place, at: Option<&Place>) {
        if let Some(sent) = &mut self.queue.borrow_mut().sent {
            sent.until = Some(until);
        }
        self.moved(at);
    }

    /// The event on its way comes to nothing.
    pub fn dropped(&self) {
        self.moved(None);
    }

    /// The page is `at` a place now, or draws nothing.
    pub fn moved(&self, at: Option<&Place>) {
        let done = |sent: &Sent| match (at, &sent.until) {
            (None, _) => true,
            (Some(at), _) if at.nonce != sent.nonce => true,
            (Some(at), Some(until)) => at.nonce != until.nonce || at.after >= until.after,
            (Some(_), None) => false,
        };
        let sent = {
            let mut queue = self.queue.borrow_mut();
            queue.sent.take_if(|sent| done(sent))
        };
        if let Some(sent) = sent {
            settle(&sent.settle);
            (self.send)();
        }
    }
}

fn settle(settle: &Function) {
    let _ = settle.call0(&JsValue::UNDEFINED);
}
