//! What a view's author has a form do once it is saved, and where the page says
//! that it wasn't.
//!
//! - `data-close-dialog` closes the nearest `<wa-dialog>`.
//! - `data-close-radio="<id>"` checks the radio with that id, which hides an
//!   overlay that is shown while another is checked. On a form it empties its
//!   fields too, so that the next is blank.
//!
//! Each waits for the answer: a form that was refused stays open with its text.

use js_sys::{Array, JSON, Reflect};
use wasm_bindgen::{JsCast, JsValue};
use web_sys::{Element, Event, FormData, HtmlFormElement};

/// Marks what closes once its save is answered. Until then it sends no other.
const SAVING: &str = "data-saving";

/// Where an event comes from, read while it is dispatched.
#[derive(Clone, Default)]
pub struct Saving {
    form: Option<HtmlFormElement>,
    dialog: Option<Element>,
    radio: Option<Element>,
    /// What the form held.
    held: Option<String>,
}

fn closest(element: &Element, selector: &str) -> Option<Element> {
    element.closest(selector).ok().flatten()
}

/// What the fields of `form` hold.
fn fields(form: &HtmlFormElement) -> Option<String> {
    let held: JsValue = FormData::new_with_form(form).ok()?.into();
    let fields = Array::from(&held);
    JSON::stringify(&fields).ok()?.as_string()
}

impl Saving {
    /// Where `event` comes from.
    pub fn of(event: &JsValue) -> Saving {
        let target = event.dyn_ref::<Event>().and_then(Event::target);
        let Some(target) = target.and_then(|target| target.dyn_into::<Element>().ok()) else {
            return Saving::default();
        };
        let form = closest(&target, "form").and_then(|form| form.dyn_into().ok());
        Saving {
            dialog: closest(&target, "[data-close-dialog]"),
            radio: closest(&target, "[data-close-radio]"),
            held: form.as_ref().and_then(fields),
            form,
        }
    }

    fn marked(&self) -> impl Iterator<Item = &Element> {
        self.dialog.iter().chain(&self.radio)
    }

    /// Whether what closes with it waits for an answer already: it is still
    /// open for that alone.
    pub fn waits(&self) -> bool {
        self.marked().any(|marked| marked.has_attribute(SAVING))
    }

    /// It is sent.
    pub fn begin(&self) {
        for marked in self.marked() {
            let _ = marked.set_attribute(SAVING, "");
        }
    }

    /// It was answered, and `saved` or not.
    pub fn end(&self, saved: bool) {
        for marked in self.marked() {
            let _ = marked.remove_attribute(SAVING);
        }
        // What was typed since isn't in it, and stays open.
        if saved && self.held == self.form.as_ref().and_then(fields) {
            self.close();
        }
    }

    fn close(&self) {
        let set = |of: &Element, name: &str, value: bool| {
            let _ = Reflect::set(of, &name.into(), &value.into());
        };
        let dialog = self.dialog.as_ref();
        if let Some(dialog) = dialog.and_then(|marked| closest(marked, "wa-dialog")) {
            set(&dialog, "open", false);
        }
        let Some(marked) = &self.radio else { return };
        let id = marked.get_attribute("data-close-radio");
        let document = marked.owner_document();
        let radio = id.zip(document);
        if let Some(radio) = radio.and_then(|(id, document)| document.get_element_by_id(&id)) {
            set(&radio, "checked", true);
            if let Some(form) = marked.dyn_ref::<HtmlFormElement>() {
                form.reset();
            }
        }
    }

    /// Where the page says what became of it: in its form, where that is in
    /// `host`, since a dialog lies over the rest, and otherwise on `host`.
    pub fn said_on(&self, host: &Element) -> Element {
        let form = self.form.clone().map(Element::from);
        let form = form.filter(|form| host.contains(Some(form)));
        form.unwrap_or_else(|| host.clone())
    }
}
