//! Link requests from sealed guests are resolved on the top page. Only
//! same-origin destinations may fall back to navigating the current tab.

use crate::page_effect;
use wasm_bindgen::{JsCast, JsValue};
use web_sys::{Document, HtmlElement, Url, window};

const ALLOWED_SCHEMES: [&str; 4] = ["http:", "https:", "mailto:", "tel:"];

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Destination {
    SameOrigin(String),
    External(String),
    Rejected,
}

/// Resolve the untrusted href with the browser URL parser before opening it.
pub(crate) fn classify(href: &str, base: &str, page_origin: &str) -> Destination {
    let Ok(url) = Url::new_with_base(href, base) else {
        return Destination::Rejected;
    };
    let protocol = url.protocol();
    if !ALLOWED_SCHEMES.contains(&protocol.as_str()) {
        return Destination::Rejected;
    }
    url.set_username("");
    url.set_password("");
    if protocol == "mailto:" || protocol == "tel:" {
        let address = url.pathname();
        let decoded = js_sys::decode_uri_component(&address)
            .map(String::from)
            .unwrap_or_default();
        if !url.host().is_empty()
            || address.starts_with('/')
            || !decoded.chars().any(char::is_alphanumeric)
        {
            return Destination::Rejected;
        }
        return Destination::External(url.href());
    }
    if url.origin() == page_origin {
        Destination::SameOrigin(url.href())
    } else {
        Destination::External(url.href())
    }
}

/// Open `href` on behalf of a guest.
///
/// Forwards until it reaches the page (see `page_effect`), then resolves the
/// href against the page's own URL — which is why a guest can send a bare
/// `/path` without knowing its own origin (it has none; it is opaque).
pub fn open_external(href: &str) {
    open_link(href, false);
}

/// Honor an explicit noopener request, including through nested portal frames.
pub fn open_isolated(href: &str) {
    open_link(href, true);
}

fn open_link(href: &str, isolated: bool) {
    if page_effect::forward(if isolated { "openIsolated" } else { "open" }, href) {
        return;
    }
    let Some(win) = window() else {
        return;
    };
    let (Ok(base), Ok(page_origin)) = (win.location().href(), win.location().origin()) else {
        return;
    };
    match classify(href, &base, &page_origin) {
        Destination::SameOrigin(url) if isolated => {
            // Opening a blank document gives us a reliable popup-blocked signal.
            // Disown the empty document before navigating to application content.
            if let Ok(Some(tab)) = win.open_with_url_and_target("about:blank", "_blank") {
                if tab.set_opener(&JsValue::NULL).is_ok() && tab.location().replace(&url).is_ok() {
                    return;
                }
                let _ = tab.close();
            }
            crate::navigate_to(&url);
        }
        Destination::SameOrigin(url) => open_same_origin(&url),
        Destination::External(url) => {
            // Only hand off to another origin or an OS handler during a user gesture.
            let activation = win.navigator().user_activation();
            if !activation.is_undefined()
                && activation.is_active()
                && let Some(document) = win.document()
            {
                open_in_new_tab(&document, &url);
            }
        }
        Destination::Rejected => web_sys::console::warn_1(&"tonk: refused an invalid link".into()),
    }
}

/// Fall back to the in-app router when the browser blocks a new tab.
fn open_same_origin(url: &str) {
    let Some(win) = window() else {
        return;
    };
    match win.open_with_url_and_target(url, "_blank") {
        Ok(Some(_)) => {}
        _ => crate::navigate_to(url),
    }
}

/// Open `url` in a new tab by synthesizing an anchor and clicking it.
///
/// An anchor rather than `window.open` because it handles all four allowed
/// schemes uniformly: `window.open("mailto:…")` can strand a blank tab, while
/// an anchor click hands off to the mail client the way a real link does.
///
/// `noopener noreferrer` because this destination is off-origin: `noopener`
/// denies it a handle on our window (reverse tabnabbing), `noreferrer` keeps
/// the space's URL out of its logs.
fn open_in_new_tab(document: &Document, url: &str) {
    let Ok(anchor) = document.create_element("a") else {
        return;
    };
    let _ = anchor.set_attribute("href", url);
    let _ = anchor.set_attribute("target", "_blank");
    let _ = anchor.set_attribute("rel", "noopener noreferrer");
    let Some(body) = document.body() else {
        return;
    };
    // Some engines only dispatch a click on a connected element.
    let _ = body.append_child(&anchor);
    if let Some(anchor) = anchor.dyn_ref::<HtmlElement>() {
        anchor.click();
    }
    anchor.remove();
}

#[cfg(all(test, target_arch = "wasm32", target_os = "unknown"))]
mod tests {
    use super::*;
    use wasm_bindgen_test::wasm_bindgen_test_configure;

    wasm_bindgen_test_configure!(run_in_browser);

    const BASE: &str = "https://tonk.example/space/abc";
    const ORIGIN: &str = "https://tonk.example";

    fn classified(href: &str) -> Destination {
        classify(href, BASE, ORIGIN)
    }

    #[dialog_common::test]
    async fn it_treats_our_own_origin_as_same_origin() {
        assert_eq!(
            classified("/space/def"),
            Destination::SameOrigin("https://tonk.example/space/def".to_owned()),
            "an in-app path should resolve against the page origin"
        );
        assert_eq!(
            classified("https://tonk.example/space/def"),
            Destination::SameOrigin("https://tonk.example/space/def".to_owned()),
            "an absolute URL on our origin is still same-origin"
        );
    }

    #[dialog_common::test]
    async fn it_treats_another_origin_as_external() {
        assert_eq!(
            classified("https://example.com/docs/x"),
            Destination::External("https://example.com/docs/x".to_owned()),
            "a cross-origin https URL should be external"
        );
        assert_eq!(
            classified("//example.com/docs/x"),
            Destination::External("https://example.com/docs/x".to_owned()),
            "a protocol-relative URL inherits the page scheme and is external"
        );
        assert_eq!(
            classified("http://example.com/"),
            Destination::External("http://example.com/".to_owned()),
            "plain http is allowed, and is external even on the same host"
        );
    }

    #[dialog_common::test]
    async fn it_names_the_address_for_mail_and_tel() {
        assert_eq!(
            classified("mailto:someone@example.com"),
            Destination::External("mailto:someone@example.com".to_owned()),
            "a mailto address should reach the external handler"
        );
        assert_eq!(
            classified("tel:+15551234567"),
            Destination::External("tel:+15551234567".to_owned()),
            "a tel number should reach the external handler"
        );
    }

    #[dialog_common::test]
    async fn it_rejects_every_scheme_outside_the_allowlist() {
        for href in [
            "javascript:alert(1)",
            "JaVaScRiPt:alert(1)",
            "  javascript:alert(1)",
            "java\nscript:alert(1)",
            "java\tscript:alert(1)",
            "\u{0000}javascript:alert(1)",
            "data:text/html,<script>alert(1)</script>",
            "blob:https://tonk.example/abc",
            "file:///etc/passwd",
            "vbscript:msgbox(1)",
            "about:blank",
            "ws://tonk.example/socket",
        ] {
            assert_eq!(
                classified(href),
                Destination::Rejected,
                "`{href}` must never be openable"
            );
        }
    }

    #[dialog_common::test]
    async fn it_rejects_an_unparseable_href() {
        assert_eq!(
            classified("http://"),
            Destination::Rejected,
            "an href the URL parser rejects should be rejected"
        );
    }

    #[dialog_common::test]
    async fn it_names_the_real_origin_when_the_href_disguises_it() {
        assert_eq!(
            classified("https://tonk.example@evil.com/"),
            Destination::External("https://evil.com/".to_owned()),
            "userinfo is not the host — the connection goes to evil.com"
        );
        assert_eq!(
            classified("https://evil.com\\@tonk.example/"),
            Destination::External("https://evil.com/@tonk.example/".to_owned()),
            "a backslash normalises to `/`, leaving tonk.example in the path"
        );
    }

    #[dialog_common::test]
    async fn it_strips_userinfo_from_the_url_it_carries() {
        assert_eq!(
            classified("https://tonk.example@evil.com/"),
            Destination::External("https://evil.com/".to_owned()),
            "a username disguising the URL as ours must not survive"
        );
        assert_eq!(
            classified("https://tonk.example:hunter2@evil.com/x?a=1#f"),
            Destination::External("https://evil.com/x?a=1#f".to_owned()),
            "a password must not survive either, and the rest of the URL must"
        );
        assert_eq!(
            classified("https://user:pw@tonk.example/x"),
            Destination::SameOrigin("https://tonk.example/x".to_owned()),
            "credentials must not survive into a same-origin navigation"
        );
        assert_eq!(
            classified("https://@evil.com/"),
            Destination::External("https://evil.com/".to_owned()),
            "an empty userinfo leaves no residue"
        );
    }

    #[dialog_common::test]
    async fn it_classifies_on_the_host_not_the_userinfo() {
        assert_eq!(
            classified("https://evil.com@tonk.example/x"),
            Destination::SameOrigin("https://tonk.example/x".to_owned()),
            "`evil.com` here is a username — the connection is to ours"
        );
    }

    #[dialog_common::test]
    async fn it_keeps_the_port_in_the_origin_it_names() {
        assert_eq!(
            classified("https://tonk.example:8443/x"),
            Destination::External("https://tonk.example:8443/x".to_owned()),
            "another port is another origin, and the port must be visible"
        );
    }

    #[dialog_common::test]
    async fn it_normalises_host_case_and_punycodes_a_homograph() {
        assert_eq!(
            classified("https://TONK.EXAMPLE/space/def"),
            Destination::SameOrigin("https://tonk.example/space/def".to_owned()),
            "host case is not significant — this is still our origin"
        );
        assert_eq!(
            classified("https://\u{0430}pple.com/"),
            Destination::External("https://xn--pple-43d.com/".to_owned()),
            "a homograph should be named in punycode, not as `apple.com`"
        );
    }

    #[dialog_common::test]
    async fn it_rejects_a_mail_or_tel_href_with_no_address() {
        assert_eq!(
            classified("mailto:"),
            Destination::Rejected,
            "a mailto with no address has no destination"
        );
        assert_eq!(
            classified("tel:"),
            Destination::Rejected,
            "a tel with no number has no destination"
        );
    }

    #[dialog_common::test]
    async fn it_names_an_origin_a_scheme_downgrade_cannot_disguise() {
        assert_eq!(
            classified("http://tonk.example/"),
            Destination::External("http://tonk.example/".to_owned()),
            "a scheme downgrade on our own hostname must not be named as us"
        );
    }

    #[dialog_common::test]
    async fn it_rejects_a_mail_or_tel_href_that_names_a_non_address() {
        for href in [
            "mailto:/x",
            "mailto://tonk.example/x",
            "mailto://user:pw@evil.com/x",
            "mailto:%20",
            "tel:.",
            "tel://evil.com/x",
        ] {
            assert_eq!(
                classified(href),
                Destination::Rejected,
                "`{href}` does not name an address and must not be openable"
            );
        }
    }

    #[dialog_common::test]
    async fn it_cannot_mistake_a_url_for_an_opaque_page_origin() {
        assert_eq!(
            classify("https://example.com/x", BASE, "null"),
            Destination::External("https://example.com/x".to_owned()),
            "`null` must never match a real URL's origin"
        );
        assert_eq!(
            classify("mailto:someone@example.com", BASE, "null"),
            Destination::External("mailto:someone@example.com".to_owned()),
            "a mailto is external regardless of the page origin"
        );
    }
}
