//! The rules for every route. See PDD001, "The Wire".
//!
//! [`router`] and [`router_with`] wrap the routes of the daemon so that:
//!
//! - The vendor routes live under [`VENDOR_PREFIX`].
//! - The Tonk routes live at the paths of Tonk, such as the routes of a branch
//!   under `/api/repository`. See PDD003, "The Routes".
//! - A request that matches no route, by path or by method, gets a 404 with a
//!   `not_found` error.
//! - Errors use the Tonk error envelope, with the Tonk status for each kind.
//!   A route can answer an error with another status, such as `409` with the
//!   kind `router`, and its `code` then names the status. A failed response
//!   that a route or an extractor gives in another shape is put into the
//!   envelope. It keeps its status and its headers.
//! - A handler that panics answers its own request with an `internal` error,
//!   and the daemon keeps its service.
//! - Every response carries `X-Sapling-Build`, errors included.
//! - Each request gets a span. An answer whose body breaks off before its end
//!   gets a second log line in the span. The answer to a `HEAD` sends no body,
//!   and a lease ends when its holder closes it, so neither gets that line.
//!
//! These rules cover every response that the routes produce. hyper answers a
//! request head that is not valid HTTP before the routes see it, so that
//! answer follows none of them. See `commands::daemon::connections`.
//!
//! No route here refuses a request for its `Accept` header. A route answers
//! its default representation when no other matches, so the daemon never
//! answers `406`.

use std::any::Any;
use std::borrow::Cow;
use std::pin::Pin;
use std::task::{Context, Poll};

use axum::body::{Body, Bytes, HttpBody};
use axum::extract::Request;
use axum::http::header::{CONTENT_LENGTH, CONTENT_TYPE};
use axum::http::{HeaderName, HeaderValue, Method, StatusCode, Uri};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::{Router, middleware};
use http_body::{Frame, SizeHint};
use tower_http::catch_panic::CatchPanicLayer;
use tower_http::set_header::SetResponseHeaderLayer;
use tower_http::trace::{DefaultMakeSpan, DefaultOnResponse, TraceLayer};
use tracing::{Level, Span};

use crate::build_id::BUILD_ID;
use crate::envelope;

/// The prefix of the routes that are specific to Sapling. See PDD001, "Vendor
/// Routes".
pub const VENDOR_PREFIX: &str = "/api/sapling";

/// The header that carries the build id of the daemon.
pub const BUILD_HEADER: HeaderName = HeaderName::from_static("x-sapling-build");

/// The kind of an error, and the HTTP status that Tonk gives it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ErrorKind {
    /// The request is malformed.
    Router,
    /// No route matches the request.
    NotFound,
    /// The daemon failed.
    Internal,
}

impl ErrorKind {
    /// The name of the kind in the envelope.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Router => "router",
            Self::NotFound => "not_found",
            Self::Internal => "internal",
        }
    }

    pub fn status(self) -> StatusCode {
        match self {
            Self::Router => StatusCode::BAD_REQUEST,
            Self::NotFound => StatusCode::NOT_FOUND,
            Self::Internal => StatusCode::INTERNAL_SERVER_ERROR,
        }
    }

    /// The kind of an error answered with `status`: `not_found` for a `404`,
    /// `router` for another 4xx, and `internal` for anything else.
    fn of(status: StatusCode) -> Self {
        if status == StatusCode::NOT_FOUND {
            Self::NotFound
        } else if status.is_client_error() {
            Self::Router
        } else {
            Self::Internal
        }
    }
}

/// The code of an open of a space that the persona joined, whose first boot
/// waits: the space is a member's, with no guest kernel yet. See PDD013,
/// "The First Boot".
pub const FIRST_BOOT_WAITS: &str = "FIRST_BOOT_WAITS";

/// An error that a route answers, in the Tonk envelope.
///
/// Its `code` does not depend on the order of [`ApiError::with_code`] and
/// [`ApiError::with_status`]: a status that is not the status of the kind
/// always names itself in `code`, and a code that a route gives names the
/// reason of an error with the status of its kind.
#[derive(Debug)]
pub struct ApiError {
    kind: ErrorKind,
    /// The status of the answer: the status of the kind, unless
    /// [`ApiError::with_status`] gives another.
    status: StatusCode,
    message: String,
    /// The code of [`ApiError::with_code`], if any.
    code: Option<&'static str>,
    /// Whether the code names the error whatever its status: see
    /// [`ApiError::with_status_and_code`].
    coded: bool,
}

impl ApiError {
    pub fn new(kind: ErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            status: kind.status(),
            message: message.into(),
            code: None,
            coded: false,
        }
    }

    /// This error, with `code` as the finer reason in the envelope, such as
    /// `INVALID_NAME`. An error answered with a status that is not the status
    /// of its kind has the code of that status instead, so a debug build
    /// refuses both.
    pub fn with_code(mut self, code: &'static str) -> Self {
        self.code = Some(code);
        self.check();
        self
    }

    /// This error, answered with `status` in place of the status of its kind,
    /// such as `409` with the kind `router`. A status that is not the status
    /// of the kind names itself in `code`, such as `CONFLICT`. See PDD001,
    /// "Errors".
    ///
    /// The kind stays the class of the status, as for an error that
    /// [`router`] puts into the envelope: a debug build refuses a status of
    /// another class, such as `409` with the kind `not_found`.
    pub fn with_status(mut self, status: StatusCode) -> Self {
        self.status = status;
        self.check();
        self
    }

    /// This error, answered with `status` and `code` together, where a
    /// design names both: `409` with `KERNEL_REFUSED` for an adoption that a
    /// check refuses (PDD013, "The Commands"). Each other error keeps the rule
    /// of [`ApiError::with_status`].
    pub fn with_status_and_code(mut self, status: StatusCode, code: &'static str) -> Self {
        self.status = status;
        self.code = Some(code);
        self.coded = true;
        self.check();
        self
    }

    /// The status of the answer.
    pub fn status(&self) -> StatusCode {
        self.status
    }

    /// The message of the envelope.
    pub fn message(&self) -> &str {
        &self.message
    }

    /// The `code` of the envelope.
    pub fn code(&self) -> Option<Cow<'static, str>> {
        if self.coded || self.status == self.kind.status() {
            self.code.map(Cow::Borrowed)
        } else {
            Some(Cow::Owned(code_of(self.status)))
        }
    }

    /// Checks, in a debug build, that the status is of the class of the kind,
    /// and that a code of the route is not lost to the code of the status.
    fn check(&self) {
        debug_assert_eq!(
            ErrorKind::of(self.status),
            self.kind,
            "the status {} is not of the kind {}",
            self.status,
            self.kind.as_str()
        );
        debug_assert!(
            self.coded || self.code.is_none() || self.status == self.kind.status(),
            "the code {:?} and the status {} of an error of kind {} exclude each other",
            self.code,
            self.status,
            self.kind.as_str()
        );
    }
}

impl From<envelope::Error> for ApiError {
    fn from(error: envelope::Error) -> Self {
        let kind = match error.kind {
            envelope::Kind::Router => ErrorKind::Router,
            envelope::Kind::NotFound => ErrorKind::NotFound,
            envelope::Kind::Internal => ErrorKind::Internal,
        };
        let api = ApiError::new(kind, error.message);
        match (StatusCode::from_u16(error.status), error.code) {
            (Ok(status), _) if status != kind.status() => api.with_status(status),
            (_, Some(code)) => api.with_code(code),
            _ => api,
        }
    }
}

impl std::fmt::Display for ApiError {
    /// The message of the error.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let code = self.code();
        let body = envelope::error_with_code(self.kind.as_str(), &self.message, code.as_deref());
        let mut response = (
            self.status,
            [(CONTENT_TYPE, HeaderValue::from_static("application/json"))],
            body,
        )
            .into_response();
        response.extensions_mut().insert(Enveloped);
        response
    }
}

/// Marks a response whose body is an error in the Tonk envelope.
#[derive(Clone, Copy, Debug)]
struct Enveloped;

/// Marks the answer of a lease, or of a subscription: a stream that ends when
/// the daemon stops, or when its holder closes the connection. A holder that
/// closes ends its stream the normal way, so the answer logs no break-off. In a
/// stop, its connection gets only `connections::LEASE_END_WAIT` to take the
/// end of the stream.
#[derive(Clone, Copy, Debug)]
pub struct Lease;

/// The most bytes of a failed response, not in the envelope, that become the
/// message of the envelope.
const MESSAGE_LIMIT: usize = 4096;

/// Serves the `vendor` routes under [`VENDOR_PREFIX`], with the rules for
/// every route. The daemon serves no route outside the prefix: the routes of
/// a branch are routes of the persona and space domains.
pub fn router(vendor: Router) -> Router {
    router_with(vendor, Router::new())
}

/// Serves the `vendor` routes under [`VENDOR_PREFIX`], and the `tonk` routes at
/// their own paths, with the rules for every route. The tests of the named
/// commands serve the routes of a branch so.
pub fn router_with(vendor: Router, tonk: Router) -> Router {
    tonk.nest(VENDOR_PREFIX, vendor)
        .fallback(no_route)
        .method_not_allowed_fallback(no_route)
        .layer(middleware::map_response(envelope_errors))
        .layer(middleware::from_fn(watch_the_end))
        // The last layer wraps the others, so a panic becomes a response
        // before the build header is set, and the span covers both.
        .layer(CatchPanicLayer::custom(panicked))
        .layer(SetResponseHeaderLayer::overriding(
            BUILD_HEADER,
            HeaderValue::from_static(BUILD_ID),
        ))
        .layer(
            TraceLayer::new_for_http()
                .make_span_with(DefaultMakeSpan::new().level(Level::INFO))
                .on_response(DefaultOnResponse::new().level(Level::INFO)),
        )
}

/// Answers a request that matches no route, by path or by method.
async fn no_route(method: Method, uri: Uri) -> ApiError {
    ApiError::new(
        ErrorKind::NotFound,
        format!("no route for {method} {}", uri.path()),
    )
}

/// Puts a failed response that is not in the Tonk envelope into it, such as
/// the plain text of an axum extractor that rejects a request. The kind
/// follows the class of the status: a 404 is `not_found`, another 4xx is
/// `router`, and a 5xx is `internal`. The text of the body, if any, is the
/// message.
///
/// The response keeps its status and its headers, such as `Retry-After` or
/// `Allow`, because they tell the client more than the kind does. A status
/// that is not the status of its kind also names itself in `code`, such as
/// `PAYLOAD_TOO_LARGE` for a `413` of kind `router`. See [`code_of`].
async fn envelope_errors(response: Response) -> Response {
    let status = response.status();
    let failed = status.is_client_error() || status.is_server_error();
    if !failed || response.extensions().get::<Enveloped>().is_some() {
        return response;
    }
    let kind = ErrorKind::of(status);
    let (mut parts, body) = response.into_parts();
    let message = axum::body::to_bytes(body, MESSAGE_LIMIT)
        .await
        .ok()
        .map(|body| String::from_utf8_lossy(&body).trim().to_owned())
        .filter(|message| !message.is_empty())
        .unwrap_or_else(|| status.to_string());
    let code = (status != kind.status()).then(|| code_of(status));
    let body = envelope::error_with_code(kind.as_str(), &message, code.as_deref());
    parts.headers.remove(CONTENT_LENGTH);
    parts
        .headers
        .insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    parts.extensions.insert(Enveloped);
    Response::from_parts(parts, Body::from(body))
}

/// The `code` of the envelope for `status`: the reason phrase of the `http`
/// crate in upper snake case, such as `PAYLOAD_TOO_LARGE` for "Payload Too
/// Large". The code follows the crate, so a phrase that the crate changes
/// changes the code. A status with no reason phrase gets its number, such as
/// `STATUS_599`.
fn code_of(status: StatusCode) -> String {
    status
        .canonical_reason()
        .map(upper_snake)
        .filter(|code| !code.is_empty())
        .unwrap_or_else(|| format!("STATUS_{}", status.as_u16()))
}

/// Puts `phrase` in the upper snake case that Tonk uses for its codes. Each
/// ASCII letter and digit stays, in upper case. Each other run of characters
/// becomes one `_`, and no `_` starts or ends the code. So "I'm a teapot"
/// gives `I_M_A_TEAPOT`.
fn upper_snake(phrase: &str) -> String {
    phrase
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(str::to_ascii_uppercase)
        .collect::<Vec<_>>()
        .join("_")
}

/// Watches the body of each answer, and logs it in the span of its request if
/// it breaks off before its end. The span logs the status as soon as the head
/// is ready, which says nothing of a streamed body that fails later, such as
/// one whose client goes away.
///
/// The server sends no body in its answer to a `HEAD`, and drops it unread. A
/// lease ends when its holder closes it. Neither is watched, so that neither
/// logs a break-off in the normal course.
async fn watch_the_end(request: Request, next: Next) -> Response {
    let head = request.method() == Method::HEAD;
    let response = next.run(request).await;
    if head || response.extensions().get::<Lease>().is_some() {
        return response;
    }
    let span = Span::current();
    response.map(|body| {
        Body::new(Watched {
            body,
            span,
            sent: 0,
            ended: false,
        })
    })
}

/// A response body that logs, when it is dropped, if it did not reach its
/// end.
struct Watched {
    body: Body,
    span: Span,
    /// The bytes of the body that the server took so far.
    sent: u64,
    ended: bool,
}

impl HttpBody for Watched {
    type Data = Bytes;
    type Error = axum::Error;

    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, axum::Error>>> {
        let this = self.get_mut();
        let polled = Pin::new(&mut this.body).poll_frame(cx);
        match &polled {
            Poll::Ready(Some(Ok(frame))) => {
                if let Some(data) = frame.data_ref() {
                    this.sent += data.len() as u64;
                }
            }
            Poll::Ready(None) => this.ended = true,
            Poll::Ready(Some(Err(_))) | Poll::Pending => {}
        }
        polled
    }

    fn is_end_stream(&self) -> bool {
        self.body.is_end_stream()
    }

    fn size_hint(&self) -> SizeHint {
        self.body.size_hint()
    }
}

impl Drop for Watched {
    fn drop(&mut self) {
        // The server stops at the length that the head gives, and does not
        // always poll the body to its end.
        if self.ended || self.body.is_end_stream() {
            return;
        }
        self.span.in_scope(|| {
            tracing::info!(bytes = self.sent, "the answer broke off before its end");
        });
    }
}

/// Answers a request whose handler panicked. The panic ends only that request.
fn panicked(panic: Box<dyn Any + Send + 'static>) -> Response<Body> {
    let reason = panic
        .downcast_ref::<&str>()
        .copied()
        .or_else(|| panic.downcast_ref::<String>().map(String::as_str))
        .unwrap_or("unknown panic");
    tracing::error!(reason, "a request handler panicked");
    ApiError::new(
        ErrorKind::Internal,
        "the daemon failed to answer the request",
    )
    .into_response()
}

#[cfg(test)]
mod tests {
    use axum::body::Body;
    use axum::extract::Path;
    use axum::http::header::{ACCEPT, CONTENT_TYPE, RETRY_AFTER};
    use axum::http::{Request, StatusCode};
    use axum::routing::{get, post};
    use serde_json::{Value, json};
    use tower::ServiceExt;

    use super::*;

    /// A route with one representation, JSON.
    async fn thing() -> impl IntoResponse {
        ([(CONTENT_TYPE, "application/json")], r#"{"ok":true}"#)
    }

    async fn panics() -> &'static str {
        panic!("a test route panics")
    }

    /// A route whose extractors reject a path that is not a number, and a
    /// body that is not UTF-8, in plain text.
    async fn number(Path(number): Path<u32>, text: String) -> String {
        format!("{number} {text}")
    }

    /// A route that fails with a bare status, a header, and no body.
    async fn fails() -> impl IntoResponse {
        (StatusCode::SERVICE_UNAVAILABLE, [(RETRY_AFTER, "1")])
    }

    /// The rules for every route, around the test routes.
    fn app() -> Router {
        router(
            Router::new()
                .route("/thing", get(thing))
                .route("/panic", get(panics))
                .route("/number/{number}", post(number))
                .route("/fails", get(fails)),
        )
    }

    async fn send(app: &Router, request: Request<Body>) -> (StatusCode, Response<Body>, Value) {
        let response = app.clone().oneshot(request).await.unwrap();
        let status = response.status();
        let (parts, body) = response.into_parts();
        let bytes = axum::body::to_bytes(body, usize::MAX).await.unwrap();
        let body = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        (status, Response::from_parts(parts, Body::empty()), body)
    }

    fn request(method: &str, path: &str) -> Request<Body> {
        Request::builder()
            .method(method)
            .uri(path)
            .body(Body::empty())
            .unwrap()
    }

    fn assert_build_header(response: &Response<Body>) {
        assert_eq!(
            response.headers().get(BUILD_HEADER).unwrap(),
            BUILD_ID,
            "{response:?}"
        );
    }

    #[test]
    fn it_gives_each_kind_the_tonk_status() {
        let table = [
            (ErrorKind::Router, "router", 400),
            (ErrorKind::NotFound, "not_found", 404),
            (ErrorKind::Internal, "internal", 500),
        ];

        for (kind, name, status) in table {
            assert_eq!(kind.as_str(), name);
            assert_eq!(kind.status().as_u16(), status, "{kind:?}");
        }
    }

    #[tokio::test]
    async fn it_answers_an_unknown_path_with_not_found() {
        let (status, response, body) = send(&app(), request("GET", "/api/sapling/nope")).await;

        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(response.headers()[CONTENT_TYPE], "application/json");
        assert_eq!(
            body,
            json!({ "error": {
                "kind": "not_found",
                "message": "no route for GET /api/sapling/nope",
            } })
        );
        assert_build_header(&response);
    }

    #[tokio::test]
    async fn it_serves_the_vendor_routes_only_under_the_vendor_prefix() {
        let (status, response, body) = send(&app(), request("GET", "/thing")).await;

        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(body["error"]["kind"], "not_found");
        assert_build_header(&response);
    }

    #[tokio::test]
    async fn it_answers_an_unknown_method_with_not_found() {
        let (status, response, body) = send(&app(), request("DELETE", "/api/sapling/thing")).await;

        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(
            body,
            json!({ "error": {
                "kind": "not_found",
                "message": "no route for DELETE /api/sapling/thing",
            } })
        );
        assert_build_header(&response);
    }

    #[tokio::test]
    async fn it_answers_the_default_representation_for_an_accept_with_no_match() {
        let request = Request::builder()
            .uri("/api/sapling/thing")
            .header(ACCEPT, "text/plain")
            .body(Body::empty())
            .unwrap();

        let (status, response, body) = send(&app(), request).await;

        assert_eq!(status, StatusCode::OK);
        assert_eq!(response.headers()[CONTENT_TYPE], "application/json");
        assert_eq!(body, json!({ "ok": true }));
        assert_build_header(&response);
    }

    #[tokio::test]
    async fn it_answers_a_panic_with_an_internal_error_and_keeps_serving() {
        let app = app();

        let (status, response, body) = send(&app, request("GET", "/api/sapling/panic")).await;

        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(body["error"]["kind"], "internal");
        assert_build_header(&response);
        let (status, _, _) = send(&app, request("GET", "/api/sapling/thing")).await;
        assert_eq!(status, StatusCode::OK);
    }

    #[tokio::test]
    async fn it_leaves_the_query_out_of_the_not_found_message() {
        let (status, _, body) = send(&app(), request("GET", "/api/sapling/nope?secret=1")).await;

        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(
            body["error"]["message"],
            "no route for GET /api/sapling/nope"
        );
    }

    #[tokio::test]
    async fn it_puts_a_rejected_path_into_the_envelope() {
        let (status, response, body) =
            send(&app(), request("POST", "/api/sapling/number/abc")).await;

        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(response.headers()[CONTENT_TYPE], "application/json");
        assert_eq!(body["error"]["kind"], "router");
        let message = body["error"]["message"].as_str().unwrap();
        assert!(body["error"].get("code").is_none(), "{body}");
        assert!(message.contains("Invalid URL"), "{message}");
        assert_build_header(&response);
    }

    #[tokio::test]
    async fn it_puts_a_rejected_body_into_the_envelope() {
        let request = Request::post("/api/sapling/number/7")
            .body(Body::from(vec![0xff, 0xfe]))
            .unwrap();

        let (status, response, body) = send(&app(), request).await;

        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(response.headers()[CONTENT_TYPE], "application/json");
        assert_eq!(body["error"]["kind"], "router");
        assert_build_header(&response);
    }

    #[tokio::test]
    async fn it_puts_a_body_over_the_limit_into_the_envelope_and_keeps_its_status() {
        let request = Request::post("/api/sapling/number/7")
            .body(Body::from(vec![b'a'; 3 * 1024 * 1024]))
            .unwrap();

        let (status, response, body) = send(&app(), request).await;

        assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
        assert_eq!(response.headers()[CONTENT_TYPE], "application/json");
        assert_eq!(body["error"]["kind"], "router");
        assert_eq!(
            body["error"]["code"],
            code_of(StatusCode::PAYLOAD_TOO_LARGE)
        );
        let message = body["error"]["message"].as_str().unwrap();
        assert!(message.contains("length limit exceeded"), "{message}");
        assert_build_header(&response);
    }

    #[tokio::test]
    async fn it_puts_a_bare_server_error_into_the_envelope_and_keeps_its_status_and_headers() {
        let (status, response, body) = send(&app(), request("GET", "/api/sapling/fails")).await;

        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(response.headers()[RETRY_AFTER], "1");
        assert_eq!(response.headers()[CONTENT_TYPE], "application/json");
        assert_eq!(
            body,
            json!({ "error": {
                "kind": "internal",
                "message": StatusCode::SERVICE_UNAVAILABLE.to_string(),
                "code": code_of(StatusCode::SERVICE_UNAVAILABLE),
            } })
        );
        assert_build_header(&response);
    }

    #[tokio::test]
    async fn it_answers_an_error_with_another_status_and_names_the_status_in_code() {
        let error = ApiError::new(ErrorKind::Router, "two personas match")
            .with_status(StatusCode::CONFLICT);

        let response = error.into_response();

        assert_eq!(response.status(), StatusCode::CONFLICT);
        assert_eq!(response.headers()[CONTENT_TYPE], "application/json");
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let body: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(
            body,
            json!({ "error": {
                "kind": "router",
                "message": "two personas match",
                "code": "CONFLICT",
            } })
        );
    }

    #[tokio::test]
    async fn it_keeps_a_409_of_a_route_as_it_is_through_the_rules_for_every_route() {
        async fn conflict() -> ApiError {
            ApiError::new(ErrorKind::Router, "two personas match").with_status(StatusCode::CONFLICT)
        }
        let app = router(Router::new().route("/conflict", get(conflict)));

        let (status, response, body) = send(&app, request("GET", "/api/sapling/conflict")).await;

        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(body["error"]["kind"], "router");
        assert_eq!(body["error"]["code"], "CONFLICT");
        assert_eq!(body["error"]["message"], "two personas match");
        assert_build_header(&response);
    }

    #[test]
    fn it_gives_no_code_for_the_status_of_the_kind() {
        let error = ApiError::new(ErrorKind::NotFound, "none").with_status(StatusCode::NOT_FOUND);

        assert_eq!(error.status, StatusCode::NOT_FOUND);
        assert_eq!(error.code(), None);
    }

    /// The code of a route stays whatever order the two calls come in, when
    /// the status is the status of the kind.
    #[test]
    fn it_keeps_the_code_of_a_route_in_either_order_with_the_status_of_the_kind() {
        let first = ApiError::new(ErrorKind::NotFound, "none")
            .with_code("PERSONA_NOT_FOUND")
            .with_status(StatusCode::NOT_FOUND);
        let second = ApiError::new(ErrorKind::NotFound, "none")
            .with_status(StatusCode::NOT_FOUND)
            .with_code("PERSONA_NOT_FOUND");

        for error in [first, second] {
            assert_eq!(error.status, StatusCode::NOT_FOUND);
            assert_eq!(error.code().as_deref(), Some("PERSONA_NOT_FOUND"));
        }
    }

    #[cfg(debug_assertions)]
    #[test]
    #[should_panic(expected = "exclude each other")]
    fn it_refuses_a_code_of_a_route_with_another_status_in_a_debug_build() {
        let _ = ApiError::new(ErrorKind::Router, "two personas match")
            .with_status(StatusCode::CONFLICT)
            .with_code("INVALID_SELECTOR");
    }

    #[cfg(debug_assertions)]
    #[test]
    #[should_panic(expected = "exclude each other")]
    fn it_refuses_another_status_after_a_code_of_a_route_in_a_debug_build() {
        let _ = ApiError::new(ErrorKind::Router, "two personas match")
            .with_code("INVALID_SELECTOR")
            .with_status(StatusCode::CONFLICT);
    }

    #[cfg(debug_assertions)]
    #[test]
    #[should_panic(expected = "is not of the kind not_found")]
    fn it_refuses_a_status_of_another_class_than_the_kind_in_a_debug_build() {
        let _ = ApiError::new(ErrorKind::NotFound, "none").with_status(StatusCode::CONFLICT);
    }

    #[test]
    fn it_puts_a_reason_phrase_in_upper_snake_case() {
        let table = [
            ("Payload Too Large", "PAYLOAD_TOO_LARGE"),
            ("Content Too Large", "CONTENT_TOO_LARGE"),
            ("I'm a teapot", "I_M_A_TEAPOT"),
            ("HTTP Version Not Supported", "HTTP_VERSION_NOT_SUPPORTED"),
            ("Gone", "GONE"),
            ("Step 2 of 3", "STEP_2_OF_3"),
            (" -- Too   Early! -- ", "TOO_EARLY"),
            ("--", ""),
        ];

        for (phrase, code) in table {
            assert_eq!(upper_snake(phrase), code, "{phrase:?}");
        }
    }

    /// The code follows the `http` crate, so the test compares it with the
    /// phrase of the crate and pins no literal.
    #[test]
    fn it_codes_each_named_status_by_its_reason_phrase() {
        let named: Vec<_> = (400..600)
            .filter_map(|number| StatusCode::from_u16(number).ok())
            .filter_map(|status| Some((status, status.canonical_reason()?)))
            .collect();

        assert!(!named.is_empty());
        for (status, phrase) in named {
            let code = code_of(status);
            assert_eq!(code, upper_snake(phrase), "{status}");
            assert!(
                code.chars()
                    .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_'),
                "{code}"
            );
        }
    }

    #[test]
    fn it_codes_a_status_with_no_reason_phrase_by_its_number() {
        let unnamed = (400..600)
            .filter_map(|number| StatusCode::from_u16(number).ok())
            .filter(|status| status.canonical_reason().is_none());

        assert_eq!(code_of(StatusCode::from_u16(599).unwrap()), "STATUS_599");
        for status in unnamed {
            assert_eq!(code_of(status), format!("STATUS_{}", status.as_u16()));
        }
    }
}
