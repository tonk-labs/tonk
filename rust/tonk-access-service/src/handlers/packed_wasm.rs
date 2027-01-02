//! Large wasm, sent as the build compressed it.
//!
//! The platform takes no asset over 25 MiB, counted before any compression,
//! and compresses the rest quickly rather than well. So for each of these
//! files, two of them over that limit, a deployment holds two compressed
//! copies instead (`rust/tonk-ui/scripts/pack-wasm.mjs`). This sends one of
//! them under the file's name, as it is: the browser decompresses it. Where
//! there are no copies (assets that were not packed), the file itself is
//! sent.

use worker::js_sys::Reflect;
use worker::wasm_bindgen::JsValue;
use worker::*;

/// The binding of the deployment's static assets.
const ASSETS: &str = "ASSETS";

/// A wasm file that deployments hold compressed copies of.
///
/// Its headers are stated here: a rule of the assets' `_headers` names the
/// file, and does not reach a response a worker builds.
pub struct Packed {
    /// The path up to the hash of the file's content, or all of it.
    path: &'static str,
    /// What follows the hash, for a file whose name carries one.
    after_hash: Option<&'static str>,
    cache_control: &'static str,
    /// Whether a page of another origin may load it.
    any_origin: bool,
}

/// For a file whose name changes with its content.
const IMMUTABLE: &str = "public, max-age=31536000, immutable";

const FILES: [Packed; 5] = [
    // The service worker's own, which it checks against a hash and keeps.
    Packed {
        path: "/worker_bg.wasm",
        after_hash: None,
        cache_control: "no-store",
        any_origin: false,
    },
    // The rest of it, where the build took it apart.
    Packed {
        path: "/worker_rest.wasm",
        after_hash: None,
        cache_control: "no-store",
        any_origin: false,
    },
    // The inline view's peer, loaded from the origin its host gives it.
    Packed {
        path: "/view-peer/tonk_view_peer_bg.wasm",
        after_hash: None,
        cache_control: "public, max-age=0, must-revalidate",
        any_origin: true,
    },
    // The page's own program.
    Packed {
        path: "/ui-",
        after_hash: Some("_bg.wasm"),
        cache_control: IMMUTABLE,
        any_origin: false,
    },
    // What a space's page runs in its frame.
    Packed {
        path: "/guest/guest_bg-",
        after_hash: Some(".wasm"),
        cache_control: IMMUTABLE,
        any_origin: false,
    },
];

impl Packed {
    /// The packed file at `path`, if it is one.
    pub fn at(path: &str) -> Option<&'static Self> {
        FILES.iter().find(|file| file.is_at(path))
    }

    fn is_at(&self, path: &str) -> bool {
        let Some(after_hash) = self.after_hash else {
            return self.path == path;
        };
        path.strip_prefix(self.path)
            .and_then(|rest| rest.strip_suffix(after_hash))
            .is_some_and(|hash| {
                !hash.is_empty() && hash.bytes().all(|byte| byte.is_ascii_alphanumeric())
            })
    }

    /// Send the file in the best encoding the browser takes.
    pub async fn serve(&self, req: Request, env: Env) -> Result<Response> {
        let assets = env.assets(ASSETS)?;
        if !matches!(req.method(), Method::Get | Method::Head) {
            return assets.fetch_request(req).await;
        }
        // Every browser takes gzip, so a client that names neither gets that.
        let (encoding, suffix) = if takes_brotli(&accepted(&req)?) {
            ("br", "br")
        } else {
            ("gzip", "gz")
        };
        let mut url = req.url()?;
        url.set_path(&format!("{}.{suffix}", req.path()));
        // The tag is the copy's own, so a browser that holds it downloads
        // nothing again.
        let asked = Headers::new();
        if let Some(held) = req.headers().get("If-None-Match")? {
            asked.set("If-None-Match", &held)?;
        }
        let mut init = RequestInit::new();
        init.with_headers(asked);
        let copy = assets.fetch(url.as_str(), Some(init)).await?;
        if !is_copy(&copy)? {
            return assets.fetch_request(req).await;
        }

        let mut response = ResponseBuilder::new()
            .with_status(copy.status_code())
            .with_header("Cache-Control", self.cache_control)?
            .with_header("Vary", "Accept-Encoding")?;
        if let Some(tag) = copy.headers().get("ETag")? {
            response = response.with_header("ETag", &tag)?;
        }
        if self.any_origin {
            response = response.with_header("Access-Control-Allow-Origin", "*")?;
        }
        if copy.status_code() == 304 {
            return Ok(response.empty());
        }
        let response = response
            .with_header("Content-Type", "application/wasm")?
            .with_header("Content-Encoding", encoding)?
            .with_encode_body(EncodeBody::Manual);
        if matches!(req.method(), Method::Head) {
            return Ok(response.empty());
        }
        Ok(response.body(copy.body().clone()))
    }
}

/// The encodings the browser takes. The network can replace the header before
/// the request gets here, and then keeps the browser's own in `cf`.
fn accepted(req: &Request) -> Result<String> {
    let cf = Reflect::get(req.inner(), &JsValue::from_str("cf"))?;
    let original = if cf.is_object() {
        Reflect::get(&cf, &JsValue::from_str("clientAcceptEncoding"))?.as_string()
    } else {
        None
    };
    match original {
        Some(original) => Ok(original),
        None => Ok(req.headers().get("Accept-Encoding")?.unwrap_or_default()),
    }
}

/// Whether `response` is about a compressed copy as it was stored. Where
/// there is none the assets answer with the app's page, and a copy they
/// encoded again is not the bytes the header would name.
fn is_copy(response: &Response) -> Result<bool> {
    let headers = response.headers();
    let page = headers
        .get("Content-Type")?
        .is_some_and(|kind| kind.starts_with("text/html"));
    Ok(matches!(response.status_code(), 200 | 304)
        && !page
        && headers.get("Content-Encoding")?.is_none())
}

/// Whether an `Accept-Encoding` header takes brotli: it names `br`, or
/// everything, at a weight that is not zero.
fn takes_brotli(accepted: &str) -> bool {
    let weight = |name: &str| {
        accepted.split(',').find_map(|entry| {
            let mut parts = entry.split(';').map(str::trim);
            if !parts.next()?.eq_ignore_ascii_case(name) {
                return None;
            }
            let weight = parts.find_map(|part| {
                let (key, value) = part.split_once('=')?;
                key.trim()
                    .eq_ignore_ascii_case("q")
                    .then(|| value.trim().parse::<f32>().unwrap_or(0.0))
            });
            Some(weight.unwrap_or(1.0))
        })
    };
    weight("br")
        .or_else(|| weight("*"))
        .is_some_and(|weight| weight > 0.0)
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::{Packed, takes_brotli};

    #[dialog_common::test]
    fn it_takes_brotli_where_the_browser_names_it() {
        for accepted in [
            "br",
            "gzip, deflate, br, zstd",
            "gzip, BR;q=0.5",
            "*",
            "gzip;q=1, *;q=0.1",
        ] {
            assert!(takes_brotli(accepted), "{accepted}");
        }
    }

    #[dialog_common::test]
    fn it_does_not_where_the_browser_does_not() {
        for accepted in [
            "",
            "gzip, deflate",
            "br;q=0, gzip",
            "br;q=0, *",
            "*;q=0",
            "brotli",
        ] {
            assert!(!takes_brotli(accepted), "{accepted}");
        }
    }

    #[dialog_common::test]
    fn it_serves_the_packed_files_and_no_other() {
        assert!(Packed::at("/worker_bg.wasm").is_some());
        assert!(Packed::at("/worker_rest.wasm").is_some());
        assert!(Packed::at("/view-peer/tonk_view_peer_bg.wasm").is_some());
        assert!(Packed::at("/ui-24b0f53d8d176ad0_bg.wasm").is_some());
        assert!(Packed::at("/guest/guest_bg-9a1c31010a8bedfa.wasm").is_some());
        for path in [
            "/ui-_bg.wasm",
            "/ui-24b0f53d8d176ad0_bg.wasm.br",
            "/ui-24b0f53d8d176ad0.js",
            "/ui-a/b_bg.wasm",
            "/guest/guest_bg.wasm",
            "/guest/guest_bg-9a1c31010a8bedfa.wasm.gz",
            "/worker_bg.wasm.br",
            "/worker.js",
            "/view-peer/worker_bg.wasm",
        ] {
            assert!(Packed::at(path).is_none(), "{path}");
        }
    }
}
