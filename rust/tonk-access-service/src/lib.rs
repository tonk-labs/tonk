//! UCAN Access Service
//!
//! This service provides UCAN-authorized access to R2 storage.
//! It receives UCAN invocation containers, verifies them using `UcanAuthorizer`,
//! and returns a service-signed permit for the one object operation the
//! invocation authorizes, served by this same worker over its R2
//! binding (see the [`permit`] module).
//!
//! ## Endpoints
//!
//! - `POST /ucan/` - Authorize a UCAN invocation container
//! - `GET|PUT|DELETE /object/{key}` - Perform a permitted object
//!   operation; the permit travels in the query string
//! - `PUT /@` - Store a same-origin shortcut target (see the
//!   [`shortcut`] module)
//! - `GET /@/{hash}` - Permanent relative redirect to the stored target, with
//!   allowlisted public referral tags forwarded
//! - `/.well-known/oauth-*`, `/register`, `/authorize`, `/token` - The
//!   OAuth authorization server for `/mcp` (see the [`oauth`] module)
//! - `/mcp` - The hosted agent's MCP endpoint, forwarded to the Host
//!   Worker over the `MCP_WORKER` service binding
//!
//! ## Request Format
//!
//! The request body should be a CBOR-encoded UCAN container following the
//! [UCAN Container spec](https://github.com/ucan-wg/container):
//!
//! ```text
//! { "ctn-v1": [invocation_bytes, delegation_0_bytes, ..., delegation_n_bytes] }
//! ```
//!
//! ## Response Format
//!
//! On success, returns a CBOR-encoded `Permit` with:
//! - `url`: the `/object/{key}` URL at this service, carrying the signed
//!   permit
//! - `method`: HTTP method (GET, PUT, DELETE)
//! - `headers`: Headers to include in the request (none)
//!
//! On failure, returns an error response with appropriate HTTP status code.

use worker::*;

/// How long a browser may cache a CORS preflight for this service, in
/// seconds.
///
/// Every content-addressed fetch is a `POST` carrying
/// `Content-Type: application/cbor`, which is not CORS-safelisted, so
/// each one is preflighted. Without a `Max-Age`, Chrome discards the
/// preflight result after five seconds and re-issues `OPTIONS`
/// mid-load, roughly doubling the requests a cold load pays for.
pub(crate) const PREFLIGHT_MAX_AGE: &str = "86400";

pub mod cached;
pub mod deletion;
pub mod describe;
pub mod email;
mod error;
mod handlers;
pub mod invitation;
#[cfg(target_arch = "wasm32")]
pub mod live;
pub mod lookup;
pub mod metering;
pub mod oauth;
#[cfg(target_arch = "wasm32")]
pub mod objects;
pub mod observability;
pub mod permit;
pub mod provisioning;
pub mod registration;
pub mod revocation;
pub mod revoke;
pub mod secret;
pub mod service;
pub mod shortcut;
pub mod socket;
pub mod store;
pub mod vault;

/// Test helpers for integration testing.
#[cfg(feature = "helpers")]
pub mod helpers;

/// Worker entrypoint
#[event(fetch)]
async fn main(req: Request, env: Env, ctx: Context) -> Result<Response> {
    secret::load(&env).await;
    // POST /ucan/ is served outside the Router: recording an invocation
    // must outlive the response, and only the fetch event's `Context`
    // can extend the isolate's life for that write.
    if matches!(req.method(), Method::Post) && req.path() == "/ucan/" {
        return handlers::ucan::serve(req, env, ctx).await;
    }
    // A socket to the access service is the space's own: its Durable
    // Object keeps it and answers what it carries.
    #[cfg(target_arch = "wasm32")]
    if matches!(req.method(), Method::Get)
        && req.path() == "/ucan/"
        && req
            .headers()
            .get("Upgrade")?
            .is_some_and(|value| value.eq_ignore_ascii_case("websocket"))
    {
        return live::connect(req, &env).await;
    }
    // The OAuth authorization server for `/mcp`, matched by path so
    // every method reaches it and it answers preflights itself.
    #[cfg(target_arch = "wasm32")]
    if let Some(endpoint) = oauth::Endpoint::of(&req.path()) {
        return handlers::oauth::serve(req, env, endpoint).await;
    }
    // `/mcp` is the hosted agent's MCP endpoint, served by the Host
    // Worker over the `MCP_WORKER` service binding. It is answered on
    // this origin because this origin is the OAuth resource the
    // authorization server issues tokens for.
    if req.path() == "/mcp" || req.path().starts_with("/mcp/") {
        return match env.service("MCP_WORKER") {
            Ok(host) => host.fetch_request(req).await,
            Err(_) => Response::error("this deployment serves no /mcp", 404),
        };
    }
    // Wasm over the size of an asset, sent as the build compressed it.
    if let Some(file) = handlers::packed_wasm::Packed::at(&req.path()) {
        return file.serve(req, env).await;
    }
    let router = Router::new();

    router
        // Browser deployment configuration must run before static assets.
        .get_async("/.well-known/tonk", handlers::config::handle)
        // The service's DID document: its ed25519 key under the host's
        // did:web name.
        .get_async(
            "/.well-known/did.json",
            handlers::registration::handle_did_document,
        )
        // Registration state probe, polled by enrolling clients.
        .get_async("/customer/:did", handlers::registration::handle_customer)
        // Lookup by email address: the `did:web` document naming the
        // customer registered under one. Two segments, so it does not
        // collide with the single-segment probe above.
        .get_async(
            "/customer/:domain/:local/did.json",
            handlers::lookup::handle,
        )
        // Service info endpoint
        .get_async("/", handlers::info::handle)
        // Health check
        .get_async("/health", handlers::health::handle)
        // UCAN authorization CORS preflight; POST is served above.
        .options_async("/ucan/", handlers::ucan::handle_options)
        // Permitted object operations: the bytes behind a `/ucan/`
        // answer. The key is everything after the prefix, slashes
        // included.
        .options_async("/object/*key", handlers::object::handle_options)
        .get_async("/object/*key", handlers::object::handle_get)
        .put_async("/object/*key", handlers::object::handle_put)
        .delete_async("/object/*key", handlers::object::handle_delete)
        // Shortcut service: permissionless same-origin link shortening
        .options_async("/@", handlers::shortcut::handle_options)
        .put_async("/@", handlers::shortcut::handle_put)
        .options_async("/@/:hash", handlers::shortcut::handle_options)
        .get_async("/@/:hash", handlers::shortcut::handle_get)
        // `HEAD` redirects exactly as `GET` does. A caller expanding a
        // short link only needs the URL the redirect lands on, so
        // serving it here spares them the app shell's body; without
        // this the router answers 405 and there is no redirect to
        // follow at all.
        .head_async("/@/:hash", handlers::shortcut::handle_get)
        // The preview's stand-in inbox for the end to end test; 404
        // wherever `TEST_INBOX` is unbound, which is everywhere else.
        .get_async("/_test/emails", handlers::test_inbox::handle)
        // 404 for everything else
        .run(req, env)
        .await
}
