//! What is sent for a page that goes.
//!
//! A page that is closed sends nothing any more: a sealed guest's requests
//! are made by the page above it, which closes with it. So whatever holds a
//! request back until an earlier one is answered leaves it here, and takes it
//! back as it sends it. Each page tells the one above; the topmost sends
//! what is left as it is closed, and a page that takes a guest down sends the
//! guest's.

use std::cell::RefCell;

use js_sys::{Array, Function, Object, Reflect};
use wasm_bindgen::JsCast;
use wasm_bindgen::JsValue;
use wasm_bindgen::prelude::Closure;
use wasm_bindgen_futures::{JsFuture, spawn_local};
use web_sys::{Headers, RequestInit, window};

/// A `POST` of JSON to a bare host-relative path.
#[derive(Clone, Debug, PartialEq)]
pub struct Request {
    /// Where to.
    pub path: String,
    /// Its headers, by name.
    pub headers: Vec<(String, String)>,
    /// The JSON.
    pub body: String,
}

impl Request {
    /// The request a message holds as `{path, headers, body}`.
    pub fn read(message: &JsValue) -> Option<Request> {
        let text = |name: &str| Reflect::get(message, &name.into()).ok()?.as_string();
        let headers = Reflect::get(message, &"headers".into()).ok()?;
        let headers = headers.dyn_ref::<Array>()?.iter().filter_map(|pair| {
            let pair = pair.dyn_into::<Array>().ok()?;
            Some((pair.get(0).as_string()?, pair.get(1).as_string()?))
        });
        Some(Request {
            path: text("path")?,
            headers: headers.collect(),
            body: text("body")?,
        })
    }

    fn message(&self) -> JsValue {
        let message = Object::new();
        let set = |name: &str, value: &JsValue| Reflect::set(&message, &name.into(), value);
        let headers = self.headers.iter();
        let headers = headers.map(|(name, value)| Array::of2(&name.into(), &value.into()));
        let _ = set("path", &self.path.as_str().into());
        let _ = set("headers", &headers.collect::<Array>());
        let _ = set("body", &self.body.as_str().into());
        message.into()
    }

    /// Ask for it now, whatever comes of it. A page that `closes` has it
    /// outlive it, which a browser takes 64 KB of at a time.
    fn send(&self, closes: bool) {
        let (Some(window), Ok(headers)) = (window(), Headers::new()) else {
            return;
        };
        for (name, value) in &self.headers {
            let _ = headers.append(name, value);
        }
        let init = RequestInit::new();
        init.set_method("POST");
        init.set_headers(&headers);
        init.set_body(&self.body.as_str().into());
        if closes {
            let _ = Reflect::set(&init, &"keepalive".into(), &JsValue::TRUE);
        }
        // Asked for here, as a page that closes runs nothing later.
        let asked = JsFuture::from(window.fetch_with_str_and_init(&self.path, &init));
        spawn_local(async move {
            let _ = asked.await;
        });
    }
}

thread_local! {
    /// What each that waits left, in the order they first did.
    static LEFT: RefCell<Vec<(String, Vec<Request>)>> = const { RefCell::new(Vec::new()) };
    static CLOSES: RefCell<Option<Closure<dyn FnMut()>>> = const { RefCell::new(None) };
}

/// The function that tells the page above, in a guest.
fn above() -> Option<(JsValue, Function)> {
    let tonk = Reflect::get(window()?.as_ref(), &"tonk".into()).ok()?;
    let will = Reflect::get(&tonk, &"will".into()).ok()?;
    Some((tonk, will.dyn_into().ok()?))
}

/// Leave `requests` in place of what `key` left before. None take it back.
pub fn leave(key: &str, requests: Vec<Request>) {
    let changed = LEFT.with_borrow_mut(|left| {
        let at = left.iter().position(|(of, _)| of == key);
        match at {
            Some(at) if requests.is_empty() => drop(left.remove(at)),
            Some(at) if left[at].1 == requests => return false,
            Some(at) => left[at].1 = requests.clone(),
            None if requests.is_empty() => return false,
            None => left.push((key.to_owned(), requests.clone())),
        }
        true
    });
    if !changed {
        return;
    }
    match above() {
        Some((tonk, will)) => {
            let requests: Array = requests.iter().map(Request::message).collect();
            let _ = will.call2(&tonk, &key.into(), &requests);
        }
        None => hear_the_page_close(),
    }
}

/// Send what those whose key starts with `prefix` left: they are gone.
pub fn send_left_by(prefix: &str) {
    send(prefix, false);
}

fn send(prefix: &str, closes: bool) {
    let left = LEFT.with_borrow(|left| {
        let theirs = left.iter().filter(|(key, _)| key.starts_with(prefix));
        theirs.cloned().collect::<Vec<_>>()
    });
    for (key, requests) in left {
        leave(&key, Vec::new());
        requests.iter().for_each(|request| request.send(closes));
    }
}

fn hear_the_page_close() {
    CLOSES.with_borrow_mut(|closes| {
        let (None, Some(window)) = (&closes, window()) else {
            return;
        };
        let heard = Closure::<dyn FnMut()>::new(|| send("", true));
        let _ = window.add_event_listener_with_callback("pagehide", heard.as_ref().unchecked_ref());
        *closes = Some(heard);
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use wasm_bindgen_test::wasm_bindgen_test_configure;

    wasm_bindgen_test_configure!(run_in_browser);

    /// `fetch` keeps what it is asked for, until this is dropped.
    struct Fetched {
        before: JsValue,
        asked: Array,
        _fetch: Closure<dyn FnMut(JsValue, JsValue) -> js_sys::Promise>,
    }

    impl Fetched {
        fn new() -> Fetched {
            let window = window().unwrap();
            let before = Reflect::get(&window, &"fetch".into()).unwrap();
            let asked = Array::new();
            let fetch = {
                let asked = asked.clone();
                Closure::<dyn FnMut(JsValue, JsValue) -> js_sys::Promise>::new(
                    move |path: JsValue, init: JsValue| {
                        let get = |name: &str| Reflect::get(&init, &name.into()).unwrap();
                        asked.push(&Array::of3(&path, &get("body"), &get("keepalive")));
                        js_sys::Promise::reject(&"nothing answers here".into())
                    },
                )
            };
            Reflect::set(&window, &"fetch".into(), fetch.as_ref()).unwrap();
            Fetched {
                before,
                asked,
                _fetch: fetch,
            }
        }

        /// The path, the body, and whether it outlives the page.
        fn asked(&self) -> Vec<(String, String, bool)> {
            let asked = self.asked.iter().map(|asked| {
                let asked = Array::from(&asked);
                let text = |at| asked.get(at).as_string().unwrap();
                (text(0), text(1), asked.get(2).is_truthy())
            });
            asked.collect()
        }
    }

    impl Drop for Fetched {
        fn drop(&mut self) {
            let _ = Reflect::set(&window().unwrap(), &"fetch".into(), &self.before);
        }
    }

    fn request(body: &str) -> Request {
        Request {
            path: "/api/fired".to_owned(),
            headers: vec![("content-type".to_owned(), "application/json".to_owned())],
            body: body.to_owned(),
        }
    }

    #[dialog_common::test]
    fn it_sends_what_is_left_once_the_page_closes() {
        let fetched = Fetched::new();
        leave("a", vec![request("1"), request("2")]);
        leave("b", vec![request("3")]);
        leave("c", vec![request("4")]);
        // It was sent itself.
        leave("a", vec![request("2")]);
        leave("c", Vec::new());
        assert!(fetched.asked().is_empty());
        for _ in 0..2 {
            let closes = web_sys::Event::new("pagehide").unwrap();
            window().unwrap().dispatch_event(&closes).unwrap();
        }
        let asked = |body: &str| ("/api/fired".to_owned(), body.to_owned(), true);
        assert_eq!(fetched.asked(), [asked("2"), asked("3")]);
    }

    #[dialog_common::test]
    fn it_sends_what_one_that_is_gone_left() {
        let fetched = Fetched::new();
        leave("1/a", vec![request("1")]);
        leave("2/a", vec![request("2")]);
        send_left_by("1/");
        let asked = ("/api/fired".to_owned(), "1".to_owned(), false);
        assert_eq!(fetched.asked(), [asked]);
        leave("2/a", Vec::new());
    }

    /// A guest tells the page above it, which sends it.
    #[dialog_common::test]
    fn it_tells_the_page_above() {
        let told = Array::new();
        let will = {
            let told = told.clone();
            Closure::<dyn FnMut(JsValue, JsValue)>::new(move |key: JsValue, requests: JsValue| {
                let requests = Array::from(&requests);
                let read = requests.iter().map(|request| Request::read(&request));
                let read: Option<Vec<_>> = read.collect();
                let expected = if told.length() == 0 {
                    vec![request("1")]
                } else {
                    Vec::new()
                };
                assert_eq!(read, Some(expected));
                told.push(&key);
            })
        };
        let window = window().unwrap();
        let before = Reflect::get(&window, &"tonk".into()).unwrap();
        let tonk = Object::new();
        Reflect::set(&tonk, &"will".into(), will.as_ref()).unwrap();
        Reflect::set(&window, &"tonk".into(), &tonk).unwrap();
        leave("a", vec![request("1")]);
        leave("a", vec![request("1")]);
        leave("a", Vec::new());
        Reflect::set(&window, &"tonk".into(), &before).unwrap();
        assert_eq!(told.length(), 2);
    }
}
