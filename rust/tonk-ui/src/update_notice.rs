//! The notice that this version of tonk is too old for what a page shows.
//!
//! A newer version of tonk can move a space, or an account, to a format an
//! older one cannot read. The service worker then leaves its sync alone and
//! says so (`{ type: "update-needed" }`), and this asks for the update.
//!
//! It is drawn by the top document because its button reloads the app, which
//! no guest frame is allowed to do. It is not modal: what this device holds
//! can still be read and edited behind it.
//!
//! A newer version can also have given a space, or the profile, its library
//! (`library: true`). All of that still syncs, and this says that there is an
//! update.
//!
//! In a trial of the next version it also says that the account is one of an
//! earlier version (`{ type: "earlier-account" }`), which a trial leaves alone,
//! and offers to sign out.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};

use serde::Deserialize;
use tonk_host::events;
use wasm_bindgen::prelude::*;
use wasm_bindgen_futures::{JsFuture, future_to_promise, spawn_local};
use web_sys::{
    CustomEvent, Document, Element, HtmlButtonElement, MessageEvent, ServiceWorkerRegistration,
};

const NOTICE_ID: &str = "tonk-update-notice";

/// What the worker says cannot be synced by this version.
#[derive(Debug, Deserialize)]
struct UpdateNeeded {
    #[serde(rename = "type")]
    kind: String,
    /// The space, by the key its address carries. Absent for the account.
    #[serde(default)]
    space: Option<String>,
    /// `false` when none of the space is on this device yet.
    #[serde(default = "here")]
    arrived: bool,
    /// The page's own join is what could not go on.
    #[serde(default)]
    join: bool,
    /// Only the library is a newer version's: everything else goes on.
    #[serde(default)]
    library: bool,
}

fn here() -> bool {
    true
}

/// What this page has been told since it loaded.
#[derive(Default)]
struct Told {
    /// Each space, and whether any of it is on this device.
    spaces: BTreeMap<String, bool>,
    account: bool,
    /// Each space that has the library of a newer version.
    libraries: BTreeSet<String>,
    /// The profile has the library of a newer version.
    library: bool,
    /// The account is one of an earlier version, and this is a trial.
    earlier: bool,
    /// The address a join could not open.
    join: Option<String>,
    /// The person closed the notice: it stays closed until the next load.
    dismissed: bool,
}

thread_local! {
    static TOLD: RefCell<Told> = RefCell::default();
}

/// What the notice is about on the page at hand.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum About {
    Space,
    Account,
    /// A space of which nothing is here: a join, or one never opened here.
    Unopened,
    /// The account, which this trial leaves to the earlier version.
    Earlier,
    /// A space or a profile with the library of a newer version.
    Library,
}

impl About {
    /// Whether its button signs out, where no update helps.
    fn signs_out(self) -> bool {
        self == Self::Earlier
    }

    fn statement(self) -> &'static str {
        match self {
            Self::Space => {
                "This space was moved by a newer version of tonk. Update the app to sync it. \
                 You can still read what is here. Changes you make are kept on this device and \
                 sent after the update."
            }
            Self::Account => {
                "Your account was moved by a newer version of tonk. Update the app to sync it. \
                 You can still use what is here. Changes you make are kept on this device and \
                 sent after the update."
            }
            Self::Unopened => {
                "This space was moved by a newer version of tonk. Update the app to open it."
            }
            Self::Library => {
                "There is an update of tonk. A newer version is in use here already, so some \
                 things may not work as they should until you update. Everything is still saved \
                 and synced."
            }
            Self::Earlier => {
                "Your account was made with an earlier version of tonk. This is a trial of the \
                 next version, which leaves it as it is: nothing in your account was changed, \
                 and your spaces are not shown here. Sign out to try this version without it."
            }
        }
    }
}

impl Told {
    /// What to say at the page `path`, if anything.
    fn about(&self, path: &str) -> Option<About> {
        if self.dismissed {
            return None;
        }
        if self.join.as_deref() == Some(path) {
            return Some(About::Unopened);
        }
        let mut segments = path.split('/').skip(1);
        let shown = (segments.next() == Some("space"))
            .then(|| segments.next())
            .flatten();
        if let Some(shown) = shown
            && let Some((_, arrived)) = self
                .spaces
                .iter()
                .find(|(space, _)| same_space(space, shown))
        {
            return Some(if *arrived {
                About::Space
            } else {
                About::Unopened
            });
        }
        if self.earlier {
            return Some(About::Earlier);
        }
        if self.account {
            return Some(About::Account);
        }
        let of_shown = |space: &String| shown.is_some_and(|shown| same_space(space, shown));
        (self.library || self.libraries.iter().any(of_shown)).then_some(About::Library)
    }
}

/// Whether a repository key and an address name one space: either may leave
/// out the `did:key:` both stand for.
fn same_space(key: &str, address: &str) -> bool {
    let address = address.replace("%3A", ":").replace("%3a", ":");
    let bare = |name: &str| name.strip_prefix("did:key:").unwrap_or(name).to_owned();
    bare(key) == bare(&address)
}

/// Listen for the worker, for the life of the page.
pub fn install() {
    let Some(window) = web_sys::window() else {
        return;
    };
    let container = window.navigator().service_worker();
    let listener = Closure::<dyn FnMut(MessageEvent)>::new(|event: MessageEvent| {
        receive(event.data());
    });
    let _ =
        container.add_event_listener_with_callback("message", listener.as_ref().unchecked_ref());
    listener.forget();
    // The worker may have said it before this page was there.
    if let Some(worker) = container.controller() {
        let listening = serde_json::json!({ "type": "listening" }).to_string();
        if let Ok(listening) = js_sys::JSON::parse(&listening) {
            let _ = worker.post_message(&listening);
        }
    }

    // A new worker took over in place: it is the update, and says again
    // whatever still holds for it.
    let replaced = Closure::<dyn FnMut()>::new(|| {
        TOLD.with_borrow_mut(|told| *told = Told::default());
        draw();
    });
    let _ = container
        .add_event_listener_with_callback("controllerchange", replaced.as_ref().unchecked_ref());
    replaced.forget();

    // Another space, or a page of none.
    let moved = Closure::<dyn FnMut()>::new(draw);
    let _ = window.add_event_listener_with_callback("popstate", moved.as_ref().unchecked_ref());
    moved.forget();

    // An account that waits to be moved is left where the page says so.
    let left = Closure::<dyn FnMut(CustomEvent)>::new(leave);
    let _ =
        window.add_event_listener_with_callback(events::SIGN_OUT, left.as_ref().unchecked_ref());
    left.forget();
}

/// Serve [`events::SIGN_OUT`]: leave the account, and load the page without it.
fn leave(event: CustomEvent) {
    event.stop_propagation();
    event.prevent_default();
    let left = future_to_promise(async {
        let left = crate::api::sign_out().await;
        left.map_err(|error| JsValue::from(js_sys::Error::new(&error.to_string())))?;
        tonk_host::reload_page();
        Ok(JsValue::UNDEFINED)
    });
    let _ = js_sys::Reflect::set(&event.detail(), &"result".into(), &left);
}

fn receive(data: JsValue) {
    let Ok(message) = serde_wasm_bindgen::from_value::<UpdateNeeded>(data) else {
        return;
    };
    let earlier = message.kind == "earlier-account";
    if message.kind != "update-needed" && !earlier {
        return;
    }
    TOLD.with_borrow_mut(|told| match message.space {
        _ if earlier => told.earlier = true,
        Some(space) if message.library => {
            told.libraries.insert(space);
        }
        None if message.library => told.library = true,
        Some(space) => {
            told.spaces.insert(space, message.arrived);
        }
        None if message.join => told.join = Some(path()),
        None => told.account = true,
    });
    draw();
}

fn path() -> String {
    web_sys::window()
        .and_then(|window| window.location().pathname().ok())
        .unwrap_or_default()
}

/// Bring the notice in line with what was told and the page shown.
fn draw() {
    let Some(document) = web_sys::window().and_then(|window| window.document()) else {
        return;
    };
    let about = TOLD.with_borrow(|told| told.about(&path()));
    let standing = document.get_element_by_id(NOTICE_ID);
    let Some(about) = about else {
        if let Some(standing) = standing {
            standing.remove();
        }
        return;
    };
    let Some(notice) = standing.or_else(|| build(&document).ok()) else {
        return;
    };
    // The worker restates it on every round of its sync: writing the same
    // text again would have it read out again.
    if let Ok(Some(statement)) = notice.query_selector("[data-update-statement]")
        && statement.text_content().as_deref() != Some(about.statement())
    {
        statement.set_text_content(Some(about.statement()));
    }
    for (button, shown) in [
        ("[data-update-now]", !about.signs_out()),
        ("[data-update-sign-out]", about.signs_out()),
    ] {
        if let Ok(Some(button)) = notice.query_selector(button) {
            let _ = button.toggle_attribute_with_force("hidden", !shown);
        }
    }
}

fn build(document: &Document) -> Result<Element, JsValue> {
    let notice = document.create_element("aside")?;
    notice.set_id(NOTICE_ID);
    notice.set_class_name("tonk-update-notice");
    notice.set_attribute("role", "status")?;
    notice.set_attribute("aria-label", "update needed")?;
    notice.set_inner_html(
        r#"<p data-update-statement></p>
<p data-update-outcome hidden></p>
<div><button type="button" data-update-dismiss>not now</button>
<button type="button" data-update-sign-out hidden>sign out</button>
<button type="button" data-update-now>update</button></div>"#,
    );
    let on_dismiss = Closure::<dyn FnMut()>::new(|| {
        TOLD.with_borrow_mut(|told| told.dismissed = true);
        draw();
    });
    if let Some(dismiss) = notice.query_selector("[data-update-dismiss]")? {
        dismiss.add_event_listener_with_callback("click", on_dismiss.as_ref().unchecked_ref())?;
    }
    on_dismiss.forget();
    let on_update = Closure::<dyn FnMut()>::new({
        let notice = notice.clone();
        move || spawn_local(update(notice.clone()))
    });
    if let Some(now) = notice.query_selector("[data-update-now]")? {
        now.add_event_listener_with_callback("click", on_update.as_ref().unchecked_ref())?;
    }
    on_update.forget();
    let on_sign_out = Closure::<dyn FnMut()>::new({
        let notice = notice.clone();
        move || spawn_local(sign_out(notice.clone()))
    });
    if let Some(button) = notice.query_selector("[data-update-sign-out]")? {
        button.add_event_listener_with_callback("click", on_sign_out.as_ref().unchecked_ref())?;
    }
    on_sign_out.forget();
    document
        .body()
        .ok_or_else(|| JsValue::from_str("no body"))?
        .append_child(&notice)?;
    Ok(notice)
}

/// Leave the account, and load the page without it.
async fn sign_out(notice: Element) {
    let button = notice
        .query_selector("[data-update-sign-out]")
        .ok()
        .flatten()
        .and_then(|button| button.dyn_into::<HtmlButtonElement>().ok());
    if let Some(button) = &button {
        button.set_disabled(true);
    }
    say(&notice, "Signing out…");
    match crate::api::sign_out().await {
        Ok(()) => tonk_host::reload_page(),
        Err(error) => {
            web_sys::console::warn_2(&"sign-out failed".into(), &error.to_string().into());
            say(&notice, "Signing out did not work. Try again.");
            if let Some(button) = &button {
                button.set_disabled(false);
            }
        }
    }
}

/// Load the new version, or say there is none yet.
///
/// The load is what takes it: a starting page waits for the worker being
/// installed and moves to it. With none, a load would only bring the same
/// notice back.
async fn update(notice: Element) {
    let button = notice
        .query_selector("[data-update-now]")
        .ok()
        .flatten()
        .and_then(|button| button.dyn_into::<HtmlButtonElement>().ok());
    if let Some(button) = &button {
        button.set_disabled(true);
    }
    // The browser may take up to a minute to answer: it lets the running
    // worker finish what it does for a page that has just loaded.
    say(&notice, "Looking for the new version…");
    let outcome = match check().await {
        Ok(true) => {
            tonk_host::reload_page();
            return;
        }
        Ok(false) => "There is no newer version here yet. Try again later.",
        Err(error) => {
            web_sys::console::warn_2(&"update check failed".into(), &error);
            "The new version could not be fetched. Check your connection and try again."
        }
    };
    say(&notice, outcome);
    if let Some(button) = &button {
        button.set_disabled(false);
    }
}

/// How the update goes, under the notice's statement.
fn say(notice: &Element, outcome: &str) {
    if let Ok(Some(line)) = notice.query_selector("[data-update-outcome]") {
        line.set_text_content(Some(outcome));
        let _ = line.remove_attribute("hidden");
    }
}

/// Whether the server has a newer version than the one running.
async fn check() -> Result<bool, JsValue> {
    let window = web_sys::window().ok_or("no window")?;
    let container = window.navigator().service_worker();
    let registration: ServiceWorkerRegistration =
        JsFuture::from(container.get_registration_with_document_url("/"))
            .await?
            .dyn_into()?;
    let before = container.controller();
    JsFuture::from(registration.update()?).await?;
    Ok(registration.installing().is_some()
        || registration.waiting().is_some()
        || container.controller() != before)
}

#[cfg(test)]
mod tests {
    use super::*;
    use wasm_bindgen_test::wasm_bindgen_test_configure;

    wasm_bindgen_test_configure!(run_in_browser);

    fn tell(message: serde_json::Value) {
        let data = js_sys::JSON::parse(&message.to_string()).expect("message");
        receive(data);
    }

    fn notice() -> Option<Element> {
        web_sys::window()?.document()?.get_element_by_id(NOTICE_ID)
    }

    #[dialog_common::test]
    fn it_speaks_of_the_space_the_page_shows() {
        let mut told = Told::default();
        told.spaces.insert("z6MkSpace".to_owned(), true);
        told.spaces.insert("z6MkUnopened".to_owned(), false);

        for shown in [
            "/space/did:key:z6MkSpace",
            "/space/did%3Akey%3Az6MkSpace/notebook/1",
            "/space/z6MkSpace",
        ] {
            assert_eq!(told.about(shown), Some(About::Space), "{shown}");
        }
        // Nothing of it is here, so nothing here can be read.
        assert_eq!(told.about("/space/z6MkUnopened"), Some(About::Unopened));
        for other in ["/", "/space", "/space/did:key:z6MkOther", "/settings"] {
            assert_eq!(told.about(other), None, "{other}");
        }
    }

    #[dialog_common::test]
    fn it_speaks_of_the_account_everywhere_and_of_a_join_where_it_ran() {
        let told = Told {
            account: true,
            join: Some("/join".to_owned()),
            ..Told::default()
        };
        assert_eq!(told.about("/"), Some(About::Account));
        assert_eq!(told.about("/join"), Some(About::Unopened));
    }

    #[dialog_common::test]
    fn it_says_there_is_an_update_where_only_the_library_is_newer() {
        let mut told = Told::default();
        told.libraries.insert("z6MkSpace".to_owned());
        assert_eq!(told.about("/space/did:key:z6MkSpace"), Some(About::Library));
        assert_eq!(told.about("/space/did:key:z6MkOther"), None);
        // One that cannot sync is what matters more.
        told.spaces.insert("z6MkSpace".to_owned(), true);
        assert_eq!(told.about("/space/did:key:z6MkSpace"), Some(About::Space));
        told.library = true;
        assert_eq!(told.about("/"), Some(About::Library));

        TOLD.with_borrow_mut(|told| *told = Told::default());
        tell(serde_json::json!({ "type": "update-needed", "library": true }));
        let standing = notice().expect("the notice");
        let text = standing.text_content().unwrap_or_default();
        assert!(text.contains("There is an update of tonk"), "{text}");
        standing.remove();
        TOLD.with_borrow_mut(|told| *told = Told::default());
    }

    #[dialog_common::test]
    fn it_offers_to_sign_out_of_an_account_a_trial_leaves_alone() {
        TOLD.with_borrow_mut(|told| *told = Told::default());
        tell(serde_json::json!({ "type": "earlier-account" }));
        let standing = notice().expect("the notice");
        let text = standing.text_content().unwrap_or_default();
        assert!(
            text.contains("nothing in your account was changed"),
            "{text}"
        );
        assert!(!text.contains("Update the app"), "{text}");
        let hidden = |button: &str| {
            let button = standing.query_selector(button).unwrap().expect("a button");
            button.has_attribute("hidden")
        };
        assert!(hidden("[data-update-now]"), "there is no update");
        assert!(!hidden("[data-update-sign-out]"));
        standing.remove();
        TOLD.with_borrow_mut(|told| *told = Told::default());
    }

    #[dialog_common::test]
    fn it_asks_for_the_update_once_and_stays_closed_when_closed() {
        TOLD.with_borrow_mut(|told| *told = Told::default());
        // What the worker says for other reasons raises nothing.
        tell(serde_json::json!({ "type": "sync" }));
        tell(serde_json::json!({ "type": "update-needed", "space": "z6MkElsewhere" }));
        assert!(notice().is_none());

        tell(serde_json::json!({ "type": "update-needed" }));
        tell(serde_json::json!({ "type": "update-needed" }));
        let standing = notice().expect("the notice");
        let text = standing.text_content().unwrap_or_default();
        assert!(text.contains("newer version of tonk"), "{text}");
        assert!(text.contains("sent after the update"), "{text}");
        assert!(
            standing
                .query_selector("[data-update-now]")
                .unwrap()
                .is_some()
        );

        standing
            .query_selector("[data-update-dismiss]")
            .unwrap()
            .expect("dismiss")
            .dyn_into::<HtmlButtonElement>()
            .unwrap()
            .click();
        assert!(notice().is_none());
        tell(serde_json::json!({ "type": "update-needed" }));
        assert!(notice().is_none(), "closed until the next load");
        TOLD.with_borrow_mut(|told| *told = Told::default());
    }
}
