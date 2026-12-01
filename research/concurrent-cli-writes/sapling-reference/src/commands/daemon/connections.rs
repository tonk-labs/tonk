//! The connections of the daemon, and how a stop ends them. See PDD001,
//! "Stopping".
//!
//! A client that connected before a stop gets its answer. It cannot send its
//! request again, because it may have sent part of its body already. So a
//! stop serves two kinds of connection that it would otherwise drop:
//!
//! - A connection that waits in the backlog of the listener. The kernel resets
//!   it when the listener closes, so the stop accepts it first.
//! - An accepted connection whose request hyper has not read yet. The graceful
//!   shutdown of hyper closes such a connection at once, with the request
//!   unread, so the stop asks for it only after the first request arrives.
//!
//! A connection that has sent no byte yet gets [`FIRST_BYTE_WAIT`] from the
//! start of the stop to begin its request. A client sends its request as soon
//! as it connects, so a connection that stays silent longer is not a client
//! with a request on its way, and it must not hold up the stop.
//!
//! The caller deletes the socket before the stop, so a new client finds no
//! socket and starts a new daemon.
//!
//! Each connection counts one request in flight from its accept. Its first
//! request keeps that count until the answer. See `in_flight`.
//!
//! A connection gets [`HEADER_READ_TIMEOUT`] to send the whole head of each
//! request, from its accept or from the end of the answer before. Then hyper
//! closes it without an answer. So a client that stalls in its request line,
//! or that keeps an idle connection open, does not hold a file descriptor, or
//! the count of the accept, for longer than that.
//!
//! hyper answers a request head that is not valid HTTP itself, before the
//! routes see it: `400`, `414` for a URI that is too long, or `431` for a head
//! that is too large. That answer has no `X-Sapling-Build` and no envelope.
//! The daemon logs it, and the timeout, once for the connection.

use std::io;
use std::os::fd::AsFd;
use std::pin::{Pin, pin};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll};
use std::time::Duration;

use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::Service;
use hyper_util::rt::{TokioIo, TokioTimer};
use hyper_util::service::TowerToHyperService;
use rustix::net::Shutdown;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::watch;
use tracing::Instrument;

use super::activity::{self, Activity};
use super::in_flight;
use crate::wire;

/// How long a stop waits for the first byte of a connection that has sent
/// none. A connection that has sent a byte gets the whole grace period.
pub const FIRST_BYTE_WAIT: Duration = Duration::from_secs(1);

/// How long a connection gets to send the whole head of a request. A client
/// sends its head as soon as it connects, and waits 10 seconds for the head
/// of the answer. So a head that takes longer comes from no client that
/// still waits.
pub const HEADER_READ_TIMEOUT: Duration = Duration::from_secs(10);

/// How long a stop waits for a lease holder to take the end of its stream. A
/// holder that reads takes it at once.
pub const LEASE_END_WAIT: Duration = Duration::from_secs(1);

/// How long the daemon waits to accept again after an accept fails, such as
/// one that finds no free file descriptor.
const ACCEPT_RETRY: Duration = Duration::from_secs(1);

/// Serves HTTP/1.1 with `app` on each connection that `listener` accepts,
/// until `stopping` turns true or its sender goes. Then it accepts the
/// connections that wait in the backlog, closes the listener, and returns.
/// Each connection counts one request in `activity` from its accept until the
/// answer to its first request, or until it closes.
///
/// Each connection runs in a task of its own, which holds a clone of
/// `stopping` until the connection closes. Once `stopping` is true, a
/// connection closes after the answer to its first request is sent. So the
/// sender of `stopping` sees its last receiver go when the last connection
/// closes, also if this task ends first, such as by a panic.
///
/// A client may shut down its half of the connection once it has sent its
/// request, as `nc -N` and `socat` do, and still read the whole answer. hyper
/// treats that end of input as an error unless `half_close` is on, and
/// `axum::serve` does not turn it on, so the daemon serves with hyper itself.
pub async fn serve(
    mut listener: UnixListener,
    app: axum::Router,
    activity: Activity,
    stopping: watch::Receiver<bool>,
) {
    let mut http = http1::Builder::new();
    http.half_close(true)
        .timer(TokioTimer::new())
        .header_read_timeout(HEADER_READ_TIMEOUT);
    // Each connection gets a span, with an id that is unique in this daemon.
    // The span of each of its requests is a child of it.
    let mut connections = 0_u64;
    let mut spawn = |stream: UnixStream| {
        connections += 1;
        let span = tracing::info_span!("connection", id = connections);
        let accepted = activity.enter_request();
        let (heard, first_byte) = watch::channel(false);
        let (started, first_request) = watch::channel(false);
        let lease = Arc::new(AtomicBool::new(false));
        let service = FirstRequest {
            service: TowerToHyperService::new(app.clone()),
            started,
            accepted: Mutex::new(Some(accepted)),
            lease: Arc::clone(&lease),
        };
        let stream = Heard { stream, heard };
        // Upgrades are on, for `open`, which hands the socket of a worker over
        // after a `101`. See `open`.
        let connection = http
            .serve_connection(TokioIo::new(stream), service)
            .with_upgrades();
        tokio::spawn(
            serve_connection(
                connection,
                first_byte,
                first_request,
                lease,
                stopping.clone(),
            )
            .instrument(span),
        );
    };
    let mut stop_accepting = stopping.clone();
    let mut stop_accepting = pin!(async move {
        // An error means that the sender is gone, which is a stop too.
        let _ = stop_accepting.wait_for(|stopping| *stopping).await;
    });
    loop {
        // When a connection and the stop are both ready, `select!` can pick
        // the stop. The connection then waits in the backlog, and the drain
        // accepts it.
        let stream = tokio::select! {
            stream = accept(&mut listener) => stream,
            () = &mut stop_accepting => break,
        };
        spawn(stream);
    }
    for stream in drain_backlog(listener) {
        spawn(stream);
    }
}

/// A connection with its service.
type Connection = http1::UpgradeableConnection<TokioIo<Heard>, FirstRequest>;

/// Serves `connection` until it closes. Once `stopping` turns true, it asks
/// the connection to close after its first request. A connection that has
/// sent no byte by [`FIRST_BYTE_WAIT`] after that closes without one. A
/// connection whose answer is a lease, which [`wire::Lease`] marks, gets
/// [`LEASE_END_WAIT`] to take the end of its stream.
async fn serve_connection(
    connection: Connection,
    mut first_byte: watch::Receiver<bool>,
    mut first_request: watch::Receiver<bool>,
    lease: Arc<AtomicBool>,
    mut stopping: watch::Receiver<bool>,
) {
    let mut connection = pin!(connection);
    let result = tokio::select! {
        result = connection.as_mut() => result,
        _ = async {
            // An error means that the stop is under way: the sender is gone.
            let _ = stopping.wait_for(|stopping| *stopping).await;
            // The connection owns the senders, so these wait for the request.
            // The grace period of the stop bounds the wait for a request that
            // has begun.
            let begun = tokio::time::timeout(
                FIRST_BYTE_WAIT,
                first_byte.wait_for(|heard| *heard),
            )
            .await
            .is_ok();
            if begun {
                let _ = first_request.wait_for(|started| *started).await;
            } else {
                tracing::debug!(
                    wait = ?FIRST_BYTE_WAIT,
                    "closing a connection that sent no request"
                );
            }
        } => {
            // A request in progress finishes, and the connection then closes.
            // An idle connection closes at once.
            connection.as_mut().graceful_shutdown();
            if !lease.load(Ordering::Relaxed) {
                connection.as_mut().await
            } else {
                // The stop ends the stream of a lease at once. A holder that
                // does not read, such as one stopped with `SIGSTOP`, leaves
                // the socket full and the end unwritten. It must not hold up
                // the stop for the whole grace period.
                close_within_lease_end_wait(
                    connection.as_mut(),
                    "closing a lease whose holder does not read",
                )
                .await
            }
        }
    };
    if let Err(error) = result {
        log_failure(&error);
    }
}

/// Serves `connection`, which is shutting down, for at most
/// [`LEASE_END_WAIT`]. Then it logs `message`, and the caller drops the
/// connection, which closes it.
async fn close_within_lease_end_wait(
    connection: Pin<&mut Connection>,
    message: &'static str,
) -> hyper::Result<()> {
    match tokio::time::timeout(LEASE_END_WAIT, connection).await {
        Ok(result) => result,
        Err(_) => {
            tracing::info!(wait = ?LEASE_END_WAIT, "{message}");
            Ok(())
        }
    }
}

/// Accepts the next connection on `listener`. A failed accept is tried again,
/// so this never fails. A connection that its client gave up before the
/// accept is skipped. Any other failure, such as no free file descriptor, is
/// logged, and the next accept waits [`ACCEPT_RETRY`], so that the loop does
/// not spin while the failure lasts.
async fn accept(listener: &mut UnixListener) -> UnixStream {
    loop {
        match listener.accept().await {
            Ok((stream, _)) => return stream,
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::ConnectionAborted
                        | io::ErrorKind::ConnectionReset
                        | io::ErrorKind::ConnectionRefused
                ) => {}
            Err(error) => {
                tracing::warn!(%error, retry = ?ACCEPT_RETRY, "cannot accept a connection");
                tokio::time::sleep(ACCEPT_RETRY).await;
            }
        }
    }
}

/// Logs the failure of a connection. A request head that is not valid HTTP,
/// and a head that does not arrive in time, never reach the routes, so they
/// get no request span. This is their only log line, in the span of the
/// connection.
fn log_failure(error: &hyper::Error) {
    if error.is_parse() {
        tracing::info!(%error, "refused a request head that is not valid HTTP");
    } else if error.is_timeout() {
        tracing::info!(
            wait = ?HEADER_READ_TIMEOUT,
            "closed a connection that sent no whole request head in time"
        );
    } else {
        tracing::debug!(%error, "a connection failed");
    }
}

/// The service of one connection, which marks when its first request
/// arrives, and hands the count of the accept to that request.
struct FirstRequest {
    service: TowerToHyperService<axum::Router>,
    started: watch::Sender<bool>,
    /// The count of the accept, until the first request takes it.
    accepted: Mutex<Option<activity::Request>>,
    /// Turns true once an answer on the connection is a lease.
    lease: Arc<AtomicBool>,
}

type Inner = TowerToHyperService<axum::Router>;

impl Service<hyper::Request<Incoming>> for FirstRequest {
    type Response = <Inner as Service<hyper::Request<Incoming>>>::Response;
    type Error = <Inner as Service<hyper::Request<Incoming>>>::Error;
    type Future = Pin<Box<dyn Future<Output = Result<Self::Response, Self::Error>> + Send>>;

    fn call(&self, mut request: hyper::Request<Incoming>) -> Self::Future {
        self.started
            .send_if_modified(|started| !std::mem::replace(started, true));
        let accepted = self
            .accepted
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        if let Some(accepted) = accepted {
            request
                .extensions_mut()
                .insert(in_flight::Count::new(accepted));
        }
        let answer = self.service.call(request);
        let lease = Arc::clone(&self.lease);
        Box::pin(async move {
            let response = answer.await?;
            if response.extensions().get::<wire::Lease>().is_some() {
                lease.store(true, Ordering::Relaxed);
            }
            Ok(response)
        })
    }
}

/// A stream that marks when its first byte arrives.
pub struct Heard {
    stream: UnixStream,
    heard: watch::Sender<bool>,
}

impl Heard {
    /// The socket of the connection, once hyper gives it back after an
    /// upgrade.
    pub fn into_stream(self) -> UnixStream {
        self.stream
    }
}

impl AsyncRead for Heard {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        let before = buf.filled().len();
        let polled = Pin::new(&mut this.stream).poll_read(cx, buf);
        if buf.filled().len() > before {
            this.heard
                .send_if_modified(|heard| !std::mem::replace(heard, true));
        }
        polled
    }
}

impl AsyncWrite for Heard {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.get_mut().stream).poll_write(cx, buf)
    }

    fn poll_write_vectored(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[io::IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.get_mut().stream).poll_write_vectored(cx, bufs)
    }

    fn is_write_vectored(&self) -> bool {
        self.stream.is_write_vectored()
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().stream).poll_flush(cx)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().stream).poll_shutdown(cx)
    }
}

/// Refuses new connections to `listener`, accepts each connection that waits
/// in its backlog, and closes it.
///
/// A connection that waits in the backlog when the listener closes is reset,
/// and its client loses its request. The socket file is gone by now, but a
/// client can still connect if it found the file before the daemon deleted
/// it. A shutdown of the listener makes the kernel refuse such a connection,
/// so the backlog that the drain empties stays empty. The client then finds
/// no socket and starts a new daemon.
fn drain_backlog(listener: UnixListener) -> Vec<UnixStream> {
    seal(&listener);
    // The accept of tokio trusts the readiness that it last saw, and can miss
    // a connection that waits. A plain accept on the non-blocking socket
    // does not.
    let listener = match listener.into_std() {
        Ok(listener) => listener,
        Err(error) => {
            tracing::warn!(%error, "cannot accept the connections that wait");
            return Vec::new();
        }
    };
    let mut streams = Vec::new();
    loop {
        match listener.accept() {
            Ok((stream, _)) => match stream
                .set_nonblocking(true)
                .and_then(|()| UnixStream::from_std(stream))
            {
                Ok(stream) => streams.push(stream),
                Err(error) => tracing::warn!(%error, "cannot serve a waiting connection"),
            },
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
            Err(error) => {
                // An accept that finds no free file descriptor ends here.
                tracing::warn!(%error, "cannot accept a waiting connection");
                break;
            }
        }
    }
    if !streams.is_empty() {
        tracing::info!(
            connections = streams.len(),
            "accepted the connections that waited"
        );
    }
    streams
}

/// Makes the kernel refuse new connections to `listener`, and keep the ones
/// that wait. Linux does this for a Unix socket that is shut down for
/// reading. Elsewhere the shutdown can fail, and the drain still accepts what
/// waits.
fn seal<T: AsFd>(listener: &T) {
    if let Err(error) = rustix::net::shutdown(listener, Shutdown::Read) {
        tracing::debug!(%error, "cannot shut down the listener");
    }
}

#[cfg(test)]
mod tests {
    use std::convert::Infallible;
    use std::io::{Read, Write};
    use std::os::unix::net;
    use std::time::Instant;

    use axum::body::{Body, Bytes};
    use axum::response::IntoResponse;
    use axum::routing::get;

    use super::*;

    /// The drain depends on this behavior of the kernel.
    #[test]
    fn it_refuses_new_connections_and_keeps_waiting_ones_after_a_seal() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s.sock");
        let listener = net::UnixListener::bind(&path).unwrap();
        listener.set_nonblocking(true).unwrap();
        let mut waiting = net::UnixStream::connect(&path).unwrap();

        seal(&listener);

        let refused = net::UnixStream::connect(&path).unwrap_err();
        assert_eq!(refused.kind(), io::ErrorKind::ConnectionRefused);
        let (mut accepted, _) = listener.accept().unwrap();
        let empty = listener.accept().unwrap_err();
        assert_eq!(empty.kind(), io::ErrorKind::WouldBlock);
        waiting.write_all(b"ping").unwrap();
        let mut ping = [0; 4];
        accepted.read_exact(&mut ping).unwrap();
        assert_eq!(&ping, b"ping");
    }

    /// A lease whose holder stops reading, as one stopped with `SIGSTOP` does,
    /// fills its socket, so the end of its stream cannot be written. The stop
    /// closes it after [`LEASE_END_WAIT`], not after the grace period.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn it_closes_a_lease_whose_holder_does_not_read_after_the_lease_end_wait() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s.sock");
        let listener = UnixListener::bind(&path).unwrap();
        // A lease that writes far faster than the probes of a real one, so
        // that the socket fills at once.
        let app = axum::Router::new().route(
            "/lease",
            get(|| async {
                let chunks = futures_util::stream::repeat_with(|| {
                    Ok::<_, Infallible>(Bytes::from(vec![b':'; 64 * 1024]))
                });
                let mut response = Body::from_stream(chunks).into_response();
                response.extensions_mut().insert(wire::Lease);
                response
            }),
        );
        let (stopping, stopped) = watch::channel(false);
        tokio::spawn(serve(listener, app, Activity::default(), stopped));
        let mut holder = net::UnixStream::connect(&path).unwrap();
        holder
            .write_all(b"GET /lease HTTP/1.1\r\nHost: sapling\r\n\r\n")
            .unwrap();
        let mut head = [0; 12];
        holder.read_exact(&mut head).unwrap();
        assert_eq!(&head, b"HTTP/1.1 200");
        // The holder reads no more, and the socket fills.
        tokio::time::sleep(Duration::from_millis(200)).await;
        let started = Instant::now();

        stopping.send_replace(true);

        tokio::time::timeout(LEASE_END_WAIT * 3, stopping.closed())
            .await
            .expect("the stop should close the lease");
        let waited = started.elapsed();
        assert!(waited >= LEASE_END_WAIT, "{waited:?}");
        assert!(
            waited < LEASE_END_WAIT + Duration::from_millis(500),
            "{waited:?}"
        );
    }
}
