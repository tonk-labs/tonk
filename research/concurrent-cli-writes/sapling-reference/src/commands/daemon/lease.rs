//! The lease route, `GET /api/sapling/lease`. See PDD001, "Leases".
//!
//! A lease is one long-lived request that keeps the daemon alive. Its answer
//! is a stream of server-sent events, each one JSON object with a `kind`:
//!
//! ```text
//! data: {"kind":"leased"}
//!
//! data: {"kind":"shutting-down"}
//! ```
//!
//! The route counts the lease before it answers, so the first event,
//! `leased`, tells the holder that the daemon will not go idle while the lease
//! is open. A lease is not a request in flight. The daemon counts the two
//! apart, and the idle rule looks at both. See `activity` and `in_flight`.
//!
//! When the daemon stops, [`Leases::close`] sends `shutting-down` to each
//! holder, and ends each stream. A lease that opens during the stop gets
//! `leased` and then `shutting-down` at once.
//! A holder that does not read, such as one stopped with `SIGSTOP`, can fill
//! its socket so that the end of the stream stays unwritten. Its connection
//! then closes after [`super::connections::LEASE_END_WAIT`], without the
//! event.
//!
//! The answer carries [`wire::Lease`]. A holder that closes its lease ends it
//! the normal way, so the daemon logs no break-off of the stream.
//!
//! The lease ends when its holder closes the connection, and the daemon must
//! notice that within one second. The daemon serves with `half_close` on, so
//! the server does not take the end of the input for the close of the
//! connection (see `connections`). So the route writes an SSE comment line to
//! each lease every [`PROBE_INTERVAL`]. A write to a closed socket fails. The
//! server then drops the connection and its stream, and the lease ends with
//! them.

use std::convert::Infallible;
use std::time::Duration;

use axum::Router;
use axum::extract::State;
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use futures_util::{StreamExt, stream};
use serde_json::json;
use tokio::sync::watch;
use tracing::Span;

use super::activity::{self, Activity};
use super::in_flight::NotInFlight;
use crate::wire;

/// How often the daemon writes a comment line to a lease with no event, to
/// find out whether the holder is gone. It is well under one second, the
/// longest time the daemon may take to notice a closed lease.
pub const PROBE_INTERVAL: Duration = Duration::from_millis(250);

/// The open leases of the daemon. Clones share them.
#[derive(Clone, Debug)]
pub struct Leases {
    activity: Activity,
    /// Turns true when the daemon starts to stop.
    closing: watch::Sender<bool>,
}

impl Leases {
    /// No leases, which count in `activity` once they open.
    pub fn new(activity: Activity) -> Self {
        Self {
            activity,
            closing: watch::Sender::new(false),
        }
    }

    /// Sends `shutting-down` to each lease holder, and closes the leases.
    pub fn close(&self) {
        tracing::info!(leases = self.activity.load().leases, "closing the leases");
        self.closing.send_replace(true);
    }
}

/// The lease route, to serve under the vendor prefix.
pub fn routes(leases: Leases) -> Router {
    Router::new().route("/lease", get(lease)).with_state(leases)
}

/// Counts a lease, and answers with its stream of events.
async fn lease(State(leases): State<Leases>) -> Response {
    let open = Open::new(&leases.activity);
    let mut closing = leases.closing.subscribe();
    let leased = stream::once(async { Ok::<_, Infallible>(event("leased")) });
    // The lease closes with its stream: when the server drops the stream
    // because the holder is gone, or when the daemon stops.
    let shutting_down = stream::once(async move {
        // An error means that the daemon is gone, which is a stop too.
        let _ = closing.wait_for(|closing| *closing).await;
        drop(open);
        Ok(event("shutting-down"))
    });
    let mut response = Sse::new(leased.chain(shutting_down))
        .keep_alive(KeepAlive::new().interval(PROBE_INTERVAL))
        .into_response();
    response.extensions_mut().insert(NotInFlight);
    response.extensions_mut().insert(wire::Lease);
    response
}

/// An event of a lease, with the JSON object `{"kind": kind}` as its data.
fn event(kind: &str) -> Event {
    Event::default().data(json!({ "kind": kind }).to_string())
}

/// An open lease, which the daemon logs as it opens and closes, in the span of
/// the request that opened it.
struct Open {
    activity: Activity,
    lease: Option<activity::Lease>,
    span: Span,
}

impl Open {
    fn new(activity: &Activity) -> Self {
        let lease = activity.enter_lease();
        tracing::info!(leases = activity.load().leases, "lease opened");
        Self {
            activity: activity.clone(),
            lease: Some(lease),
            span: Span::current(),
        }
    }
}

impl Drop for Open {
    fn drop(&mut self) {
        drop(self.lease.take());
        self.span.in_scope(|| {
            tracing::info!(leases = self.activity.load().leases, "lease closed");
        });
    }
}

#[cfg(test)]
mod tests {
    use std::pin::Pin;
    use std::time::Instant;

    use axum::body::{Body, Bytes, HttpBody};
    use axum::http::header::CONTENT_TYPE;
    use axum::http::{Request, StatusCode};
    use tower::ServiceExt;

    use super::*;

    /// Opens a lease on `leases`, and returns the answer.
    async fn open(leases: &Leases) -> Response {
        routes(leases.clone())
            .oneshot(Request::get("/lease").body(Body::empty()).unwrap())
            .await
            .unwrap()
    }

    /// The next frame of `body`, or `None` at its end.
    async fn next_frame(body: &mut Body) -> Option<Bytes> {
        std::future::poll_fn(|cx| Pin::new(&mut *body).poll_frame(cx))
            .await
            .map(|frame| frame.unwrap().into_data().unwrap())
    }

    #[tokio::test]
    async fn it_counts_the_lease_and_sends_leased_first() {
        let activity = Activity::default();
        let leases = Leases::new(activity.clone());

        let response = open(&leases).await;

        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()[CONTENT_TYPE], "text/event-stream");
        assert!(response.extensions().get::<NotInFlight>().is_some());
        assert!(response.extensions().get::<wire::Lease>().is_some());
        assert_eq!(activity.load().leases, 1);
        let mut body = response.into_body();
        assert_eq!(
            next_frame(&mut body).await.unwrap(),
            "data: {\"kind\":\"leased\"}\n\n"
        );
        assert_eq!(activity.load().leases, 1, "the lease stays open");
    }

    #[tokio::test]
    async fn it_closes_the_lease_when_its_stream_drops() {
        let activity = Activity::default();
        let leases = Leases::new(activity.clone());
        let response = open(&leases).await;

        drop(response);

        assert_eq!(activity.load().leases, 0);
    }

    #[tokio::test]
    async fn it_writes_a_comment_line_to_a_quiet_lease() {
        let leases = Leases::new(Activity::default());
        let mut body = open(&leases).await.into_body();
        next_frame(&mut body).await.unwrap();
        let waited = Instant::now();

        let probe = next_frame(&mut body).await.unwrap();

        assert!(probe.starts_with(b":"), "{probe:?}");
        assert!(waited.elapsed() < PROBE_INTERVAL * 2);
    }

    #[tokio::test]
    async fn it_sends_shutting_down_and_ends_the_stream_on_close() {
        let activity = Activity::default();
        let leases = Leases::new(activity.clone());
        let mut body = open(&leases).await.into_body();
        next_frame(&mut body).await.unwrap();

        leases.close();

        assert_eq!(
            next_frame(&mut body).await.unwrap(),
            "data: {\"kind\":\"shutting-down\"}\n\n"
        );
        assert_eq!(next_frame(&mut body).await, None);
        assert_eq!(activity.load().leases, 0);
    }

    #[tokio::test]
    async fn it_sends_leased_then_shutting_down_to_a_lease_that_opens_during_a_stop() {
        let leases = Leases::new(Activity::default());
        leases.close();

        let mut body = open(&leases).await.into_body();

        assert_eq!(
            next_frame(&mut body).await.unwrap(),
            "data: {\"kind\":\"leased\"}\n\n"
        );
        assert_eq!(
            next_frame(&mut body).await.unwrap(),
            "data: {\"kind\":\"shutting-down\"}\n\n"
        );
        assert_eq!(next_frame(&mut body).await, None);
    }
}
