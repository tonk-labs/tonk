//! The bar's notice line: a short message that goes away by itself, and the
//! commands that use it to say that they were refused.

use js_sys::{Date, Function, JSON, Promise, Reflect};
use wasm_bindgen::{JsCast, JsValue, closure::Closure};
use wasm_bindgen_futures::{JsFuture, spawn_local};
use web_sys::{Element, HtmlElement, window};

use crate::shadow;

/// Set on the bar while its notice line shows. Its value tells a newer
/// notice from the one a timer was started for.
const SHOWN_ATTR: &str = "data-agent-connected";

/// Set beside [`SHOWN_ATTR`] when the notice is a refusal: no check mark.
const REFUSED_ATTR: &str = "data-refused";

/// How long a refusal is shown.
const REFUSED_MS: i32 = 8_000;

fn line(bar: &HtmlElement) -> Option<Element> {
    bar.shadow_root()?
        .query_selector(".agent-notice")
        .ok()
        .flatten()
}

/// Take the notice away.
pub(crate) fn clear(bar: &HtmlElement) {
    let _ = bar.remove_attribute(SHOWN_ATTR);
    let _ = bar.remove_attribute(REFUSED_ATTR);
    if let Some(line) = line(bar) {
        line.set_text_content(None);
    }
}

/// Show `text` on `bar` for `duration` milliseconds.
pub(crate) fn show(bar: &HtmlElement, text: &str, duration: i32) {
    show_as(bar, text, duration, false);
}

fn show_as(bar: &HtmlElement, text: &str, duration: i32, refused: bool) {
    let Some(win) = window() else { return };
    // The token prevents an older timeout from retiring a newer notice.
    let token = format!("{}-{}", Date::now(), js_sys::Math::random());
    if let Some(line) = line(bar) {
        line.set_text_content(Some(text));
    }
    let _ = bar.toggle_attribute_with_force(REFUSED_ATTR, refused);
    let _ = bar.set_attribute(SHOWN_ATTR, &token);
    let bar = bar.clone();
    let retire = Closure::once_into_js(move || {
        if bar.get_attribute(SHOWN_ATTR).as_deref() == Some(&token) {
            clear(&bar);
            shadow::emit(&bar, "fabb-notice-retired", &JsValue::NULL);
        }
    });
    let _ =
        win.set_timeout_with_callback_and_timeout_and_arguments_0(retire.unchecked_ref(), duration);
}

/// Send `claim` through `window.tonk.transact` and show `refused` on `bar`
/// if it is not taken. A no-op wherever the bridge is not installed.
///
/// An answer says that the command was taken, not that it was carried out.
pub(crate) fn transact(bar: Option<HtmlElement>, claim: &serde_json::Value, refused: &str) {
    let Some(tonk) = window().and_then(|win| Reflect::get(&win, &"tonk".into()).ok()) else {
        return;
    };
    let Some(transact) = Reflect::get(&tonk, &"transact".into())
        .ok()
        .and_then(|value| value.dyn_into::<Function>().ok())
    else {
        return;
    };
    let Ok(claim) = JSON::parse(&claim.to_string()) else {
        return;
    };
    let answer = transact.call1(&tonk, &claim);
    let refused = refused.to_owned();
    spawn_local(async move {
        let answer = match answer {
            Ok(answer) => JsFuture::from(Promise::resolve(&answer)).await,
            Err(error) => Err(error),
        };
        if let Err(error) = answer {
            web_sys::console::warn_2(&refused.as_str().into(), &error);
            if let Some(bar) = bar {
                show_as(&bar, &refused, REFUSED_MS, true);
            }
        }
    });
}

#[cfg(all(test, target_arch = "wasm32", target_os = "unknown"))]
mod tests {
    use super::*;
    use wasm_bindgen_test::wasm_bindgen_test_configure;

    wasm_bindgen_test_configure!(run_in_browser);

    /// A bar with a notice line, and a bridge that answers with `answer`.
    fn bar(answer: &str) -> HtmlElement {
        let document = window().unwrap().document().unwrap();
        let bar: HtmlElement = document.create_element("div").unwrap().dyn_into().unwrap();
        let init = web_sys::ShadowRootInit::new(web_sys::ShadowRootMode::Open);
        bar.attach_shadow(&init)
            .unwrap()
            .set_inner_html(r#"<span class="agent-notice"></span>"#);
        document.body().unwrap().append_child(&bar).unwrap();
        let tonk = js_sys::Object::new();
        let transact = Function::new_with_args("claim", &format!("return {answer}"));
        Reflect::set(&tonk, &"transact".into(), &transact).unwrap();
        Reflect::set(&window().unwrap(), &"tonk".into(), &tonk).unwrap();
        bar
    }

    async fn settle() {
        let promise = Promise::new(&mut |done, _| {
            window()
                .unwrap()
                .set_timeout_with_callback_and_timeout_and_arguments_0(&done, 20)
                .unwrap();
        });
        JsFuture::from(promise).await.unwrap();
    }

    fn text(bar: &HtmlElement) -> String {
        line(bar).unwrap().text_content().unwrap_or_default()
    }

    #[dialog_common::test]
    async fn it_says_that_a_command_was_refused() {
        let bar = bar("Promise.reject(new Error('HTTP 500'))");
        transact(
            Some(bar.clone()),
            &serde_json::json!({}),
            "The name was not saved.",
        );
        settle().await;
        assert_eq!(text(&bar), "The name was not saved.");
        assert!(bar.has_attribute(REFUSED_ATTR));
        clear(&bar);
        assert!(!bar.has_attribute(SHOWN_ATTR));
        bar.remove();
    }

    #[dialog_common::test]
    async fn it_says_nothing_when_a_command_is_taken() {
        let bar = bar("Promise.resolve({})");
        transact(Some(bar.clone()), &serde_json::json!({}), "refused");
        settle().await;
        assert_eq!(text(&bar), "");
        assert!(!bar.has_attribute(SHOWN_ATTR));
        bar.remove();
    }
}
