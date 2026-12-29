//! What the overlay knows of a display it points at.
//!
//! A display is drawn by the worker, and what stands on the page says neither
//! which field filled what nor what a handler sends. Until the worker says
//! that too, the overlay shows what the element itself names: the concept,
//! the view and whether it is of one entity.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use web_sys::{Element, Node};

use super::command::Command;
use super::slot::{Slot, Snapshot};

/// Something the overlay asks a display to do.
///
/// A command rather than a method call because acting on it re-enters
/// the display's own frame path, which borrows its state — so the
/// registry must hand the work back with nothing borrowed, not run it
/// while holding a `Ref`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Control {
    /// Start or stop recording entity frames. Recording runs only
    /// while a display is observed.
    Record(bool),
    /// Show the frame at this position, or go live.
    Seek(Option<usize>),
    /// Hold at whatever is on screen.
    Hold,
    /// Step this many frames, holding if live.
    Step(i32),
}

/// A display's control channel.
pub type Controller = Rc<dyn Fn(Control)>;

thread_local! {
    /// True while an overlay is observing something.
    static ARMED: Cell<bool> = const { Cell::new(false) };
    /// Nodes that changed since the overlay last drained this. Only filled
    /// while [`armed`].
    static CHANGES: RefCell<Vec<Node>> = const { RefCell::new(Vec::new()) };
    /// Elements that sent a command since the last drain, with the command.
    /// Only filled while [`armed`].
    static DISPATCHES: RefCell<Vec<(Element, String)>> = const { RefCell::new(Vec::new()) };
}

/// Whether an overlay is observing.
pub fn armed() -> bool {
    ARMED.with(Cell::get)
}

/// Turn change recording on or off. Turning it off drops whatever was
/// queued: those flashes belong to an observation that has ended.
pub fn set_armed(on: bool) {
    ARMED.with(|armed| armed.set(on));
    if !on {
        CHANGES.with(|changes| changes.borrow_mut().clear());
        DISPATCHES.with(|dispatches| dispatches.borrow_mut().clear());
    }
}

/// Take every change recorded since the last drain.
pub fn drain_changes() -> Vec<Node> {
    CHANGES.with(|changes| std::mem::take(&mut *changes.borrow_mut()))
}

/// Take every dispatch recorded since the last drain.
pub fn drain_dispatches() -> Vec<(Element, String)> {
    DISPATCHES.with(|dispatches| std::mem::take(&mut *dispatches.borrow_mut()))
}

/// `host`'s control channel, where its view can be held.
pub fn control(_host: &Element) -> Option<Controller> {
    None
}

/// What `host` shows.
pub fn display_facts(host: &Element) -> Option<Snapshot> {
    let named = |name| host.get_attribute(name).filter(|value| !value.is_empty());
    Some(Snapshot {
        model: named("model"),
        facet: named("data-view-facet"),
        directory: named("entity").is_none(),
        ..Snapshot::default()
    })
}

/// What the view filled inside `host`, each with the node it is in.
pub fn slots_under(_host: &Element) -> Vec<(Slot, Option<Node>)> {
    Vec::new()
}

/// The commands the handlers inside `host` send, each with its element.
pub fn commands_under(_host: &Element) -> Vec<(Command, Element)> {
    Vec::new()
}
