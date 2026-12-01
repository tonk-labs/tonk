//! The count of requests in flight. See PDD001, "When the Daemon Is Idle".
//!
//! A request is in flight from the time the daemon accepts it until hyper
//! takes the last frame of the response body. The connection enters a
//! [`Count`] for its first request at the accept, so a request head that
//! arrives slowly is in flight too, and the request carries that count to
//! [`track`]. [`track`] enters a count for each later request once it reaches
//! the routes, and holds the count in the response body. hyper drops the body
//! when it takes the last frame, or when the connection closes first, and the
//! count drops with it.
//!
//! So the count can end before the last byte is sent. hyper puts each frame
//! in its write buffer, and writes the buffer to the socket as the client
//! reads. It takes a frame while the buffer has room, so the end of a
//! response can still be in the buffer when the count drops. A stop does not
//! wait for the count. It waits for the connections themselves, so it sends
//! that end too, also a stop that the idle timer starts. See `daemon`, step 4
//! of the stop.
//!
//! The time between two requests on one connection is not in flight.
//!
//! A lease is not in flight either. The lease route counts its lease before it
//! answers, and marks its response [`NotInFlight`]. [`track`] then drops the
//! count of the request instead of holding it in the body, so the daemon never
//! looks idle between the two counts.

use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use axum::body::{Body, Bytes, HttpBody};
use axum::extract::{Request, State};
use axum::middleware::Next;
use axum::response::Response;
use http_body::{Frame, SizeHint};

use super::activity::{self, Activity};

/// One request in flight, which a request can carry in its extensions.
#[derive(Clone, Debug)]
pub struct Count {
    _request: Arc<activity::Request>,
}

impl Count {
    /// Wraps `request`, a count that the caller entered.
    pub fn new(request: activity::Request) -> Self {
        Self {
            _request: Arc::new(request),
        }
    }
}

/// Marks a response that is not in flight once its head is ready, such as a
/// lease, which the daemon counts on its own.
#[derive(Clone, Copy, Debug)]
pub struct NotInFlight;

/// A middleware that counts each request in `activity` until hyper takes the
/// last frame of its response, or until its route answers with
/// [`NotInFlight`].
pub async fn track(State(activity): State<Activity>, mut request: Request, next: Next) -> Response {
    // The first request of a connection keeps the count of the accept, so
    // the count neither drops nor doubles when the request arrives.
    let count = request
        .extensions_mut()
        .remove::<Count>()
        .unwrap_or_else(|| Count::new(activity.enter_request()));
    let response = next.run(request).await;
    if response.extensions().get::<NotInFlight>().is_some() {
        return response;
    }
    response.map(|body| {
        Body::new(Tracked {
            body,
            _count: count,
        })
    })
}

/// A response body that holds its request in flight until it is dropped.
struct Tracked {
    body: Body,
    _count: Count,
}

impl HttpBody for Tracked {
    type Data = Bytes;
    type Error = axum::Error;

    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, axum::Error>>> {
        Pin::new(&mut self.get_mut().body).poll_frame(cx)
    }

    fn is_end_stream(&self) -> bool {
        self.body.is_end_stream()
    }

    fn size_hint(&self) -> SizeHint {
        self.body.size_hint()
    }
}

#[cfg(test)]
mod tests {
    use axum::Router;
    use axum::http::StatusCode;
    use axum::middleware;
    use axum::response::IntoResponse;
    use axum::routing::get;
    use tower::ServiceExt;

    use super::*;

    fn app(activity: &Activity) -> Router {
        let seen = activity.clone();
        Router::new()
            .route(
                "/",
                get(move || async move { seen.load().in_flight.to_string() }),
            )
            .layer(middleware::from_fn_with_state(activity.clone(), track))
    }

    #[tokio::test]
    async fn it_counts_a_request_until_its_body_is_sent() {
        let activity = Activity::default();

        let response = app(&activity)
            .oneshot(Request::get("/").body(Body::empty()).unwrap())
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(activity.load().in_flight, 1, "the body is not sent yet");
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        assert_eq!(&body[..], b"1", "the handler counts its own request");
        assert_eq!(activity.load().in_flight, 0);
    }

    #[tokio::test]
    async fn it_stops_counting_a_request_whose_route_answers_not_in_flight() {
        let seen = Activity::default();
        let activity = seen.clone();
        let app = Router::new()
            .route(
                "/",
                get(move || async move {
                    let in_flight = seen.load().in_flight.to_string();
                    let mut response = in_flight.into_response();
                    response.extensions_mut().insert(NotInFlight);
                    response
                }),
            )
            .layer(middleware::from_fn_with_state(activity.clone(), track));
        let mut request = Request::get("/").body(Body::empty()).unwrap();
        request
            .extensions_mut()
            .insert(Count::new(activity.enter_request()));

        let response = app.oneshot(request).await.unwrap();

        assert_eq!(activity.load().in_flight, 0, "the body is not in flight");
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        assert_eq!(&body[..], b"1", "the route runs in flight");
    }

    #[tokio::test]
    async fn it_keeps_the_count_of_the_accept_for_the_first_request() {
        let activity = Activity::default();
        let mut request = Request::get("/").body(Body::empty()).unwrap();
        request
            .extensions_mut()
            .insert(Count::new(activity.enter_request()));

        let response = app(&activity).oneshot(request).await.unwrap();

        assert_eq!(activity.load().in_flight, 1, "the body holds the one count");
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        assert_eq!(&body[..], b"1", "the request counts once");
        assert_eq!(activity.load().in_flight, 0);
    }
}
