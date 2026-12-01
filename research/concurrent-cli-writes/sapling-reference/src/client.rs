//! The transport of the client commands: HTTP/1.1 over the Unix socket of the
//! daemon. See PDD001, "Reaching the Daemon" and "The Client Output".
//!
//! A client command sends one request and prints the result. By default it
//! prints short text for a person. With `--json` it prints the response body
//! of the daemon unchanged, and its own errors in the Tonk error envelope, so
//! an agent reads one error shape. Standard output holds only the result;
//! everything else goes to standard error.
//!
//! When the daemon is another build than the client, the client writes one
//! warning to standard error and completes the request. See PDD001, "Builds
//! That Differ". The check sits where the head of every answer arrives, so
//! each request makes it, whatever its method or body.
//!
//! The exit code follows the answer:
//!
//! | Answer                                        | Exit |
//! | --------------------------------------------- | ---- |
//! | 2xx                                           | `0`  |
//! | 4xx                                           | `1`  |
//! | 5xx, or another status                        | `70` |
//! | No daemon to connect to                       | `69` |
//! | A local IO failure                            | `4`  |
//! | A bad configuration; see [`Exit::Config`]     | `78` |
//! | Any other failure of the client               | `70` |
//!
//! A daemon that accepts the connection but does not answer, such as one that
//! is stopped with `SIGSTOP`, counts as no daemon after [`ANSWER_WAIT`]. The
//! wait covers the connection and the head of the answer only, not the body,
//! because a body, such as that of a subscription, streams for as long as it
//! needs.
//!
//! A daemon can answer before it reads the whole body of a request, and close
//! the connection, as when it refuses a request in the middle of an upload.
//! The client still reads and reports that answer. See [`Socket`].
//!
//! A client that does auto-start runs the connect loop of PDD001 when it
//! cannot connect. See [`Client::auto_start`]. Only a failed connection starts
//! a daemon. A daemon that accepts the connection and does not answer in time
//! is alive and holds the instance lock, so a new daemon would only exit `75`.
//!
//! The connect loop also tests the data lock while the instance lock is free,
//! as PDD002, "The Client Finds an Overlap" gives. A data lock that stays held
//! for [`data_lock::RETRY`] while the instance lock stays free is an overlap:
//! a daemon of another runtime directory owns the data directory. The client
//! then exits `78` with the kind `data_dir`, and starts no daemon.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::fmt;
use std::io::{self, Read, Write};
use std::ops::ControlFlow;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use bytes::Bytes;
use http_body::Frame;
use http_body_util::{BodyExt, Either, Empty, Full};
use hyper::body::Incoming;
use hyper::client::conn::http1;
use hyper::header::{
    ACCEPT, AUTHORIZATION, CONNECTION, CONTENT_TYPE, HOST, HeaderMap, HeaderValue, UPGRADE,
};
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use serde_json::Value;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::UnixStream;
use tokio::signal::unix::{Signal, SignalKind, signal};
use tokio::sync::mpsc;
use tracing::Instrument;

use crate::auto_start;
use crate::build_id::BUILD_ID;
use crate::commands::daemon;
use crate::data_dir::{DataDir, DataDirError};
use crate::data_lock::{self, DataLockError, Taken};
use crate::dialog::Did;
use crate::exit::Exit;
use crate::instance_lock::LockError;
use crate::output::{self, WriteError, diagnose};
use crate::runtime_dir::{RuntimeDir, RuntimeDirError};
use crate::sse;
use crate::wire::BUILD_HEADER;

/// The host of every request. The socket selects the daemon, so the host is
/// only a name for the `Host` header.
const HOST_NAME: &str = "sapling";

/// The type of a stream of server-sent events, which the `Accept` header of a
/// subscription names.
const EVENT_STREAM: &str = "text/event-stream";

/// How long the client waits to connect, and then for the head of the answer.
const ANSWER_WAIT: Duration = Duration::from_secs(10);

/// How long the client waits for the head of the answer of an open, at least:
/// the daemon starts the worker before it answers, and the first start of a
/// guest kernel compiles it. See `commands::daemon::cache`.
const OPEN_WAIT: Duration = Duration::from_secs(120);

/// How long the connect loop of auto-start tries to reach a daemon.
///
/// A client that comes during a stop waits for the old daemon to unlock, and
/// then starts a new one. So the deadline exceeds the longest stop,
/// [`daemon::LONGEST_STOP`] (6 seconds), by far more than the few
/// milliseconds that a new daemon takes to start.
const START_DEADLINE: Duration = Duration::from_secs(10);

const _: () = assert!(
    START_DEADLINE.as_millis() >= daemon::LONGEST_STOP.as_millis() + 3_000,
    "the connect loop must outlast the longest stop of a daemon"
);

/// The first wait of the connect loop. A daemon takes a few milliseconds to
/// take the lock, so a shorter wait would only start more daemons that lose.
const FIRST_BACKOFF: Duration = Duration::from_millis(10);

/// The longest wait of the connect loop.
const LAST_BACKOFF: Duration = Duration::from_millis(250);

/// The most bytes that the client reads from a streamed body at once.
const CHUNK: usize = 64 * 1024;

/// How many chunks of a streamed body wait to be sent, at most. The client
/// reads no further ahead, so its memory stays flat for a body of any size.
const CHUNKS_AHEAD: usize = 4;

/// A client of the daemon of one runtime directory.
pub struct Client {
    runtime: tokio::runtime::Runtime,
    runtime_dir: RuntimeDir,
    socket: PathBuf,
    answer_wait: Cell<Duration>,
    auto_start: Option<AutoStart>,
    /// Where the warning about another build goes: standard error, except in
    /// a test.
    warnings: RefCell<Box<dyn Write>>,
    /// Whether the client warned that the daemon is another build. A command
    /// makes one client, so it warns once, however many requests it sends and
    /// however often the connect loop tries again.
    warned: Cell<bool>,
    /// Whether the connect loop of this client started a daemon.
    started: Cell<bool>,
    /// The DID that each selector resolved to, for the life of the command:
    /// a persona selector by itself, and a space selector with the persona
    /// that it resolved among. See PDD007, "The CLI".
    resolved: RefCell<HashMap<(Option<Did>, String), Did>>,
    /// The selectors that commands before this one resolved. See
    /// `selector_cache`.
    selectors: crate::selector_cache::SelectorCache,
}

/// How a client that does auto-start reaches a daemon.
struct AutoStart {
    /// The data directory of the client, whose data lock the connect loop
    /// tests while the instance lock is free.
    data_dir: DataDir,
    /// How long the connect loop tries to reach a daemon.
    deadline: Duration,
    /// Starts a daemon, and does not wait for it.
    start: Box<dyn Fn() -> io::Result<()>>,
}

impl Client {
    /// A client that sends every request through the socket of
    /// `runtime_dir`. It connects only when it sends a request, so it creates
    /// no file, but the one where a call keeps the selectors that it resolved
    /// (see `selector_cache`).
    pub fn new(runtime_dir: &RuntimeDir) -> Result<Self, ClientError> {
        Self::with_answer_wait(runtime_dir, ANSWER_WAIT)
    }

    /// A client as [`Client::new`] makes, which waits `answer_wait` to
    /// connect, and then for the head of each answer.
    fn with_answer_wait(
        runtime_dir: &RuntimeDir,
        answer_wait: Duration,
    ) -> Result<Self, ClientError> {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|error| {
                ClientError::Internal(format!("cannot start the async runtime: {error}"))
            })?;
        Ok(Self {
            runtime,
            runtime_dir: runtime_dir.clone(),
            socket: runtime_dir.socket_path(),
            answer_wait: Cell::new(answer_wait),
            auto_start: None,
            warnings: RefCell::new(Box::new(io::stderr())),
            warned: Cell::new(false),
            started: Cell::new(false),
            resolved: RefCell::new(HashMap::new()),
            selectors: crate::selector_cache::SelectorCache::of(runtime_dir),
        })
    }

    /// The DID that `selector` resolved to before in this command, among the
    /// spaces of `persona`, or among the personas with no `persona`.
    pub fn resolved(&self, persona: Option<&Did>, selector: &str) -> Option<Did> {
        self.resolved
            .borrow()
            .get(&(persona.cloned(), selector.to_owned()))
            .cloned()
    }

    /// The selectors that commands before this one resolved, which a call
    /// uses only while the grant shows that the state they resolved against
    /// is the same. See `selector_cache`.
    pub fn selector_cache(&self) -> &crate::selector_cache::SelectorCache {
        &self.selectors
    }

    /// Keeps `did` as what `selector` resolves to, as [`Client::resolved`]
    /// gives it.
    pub fn remember(&self, persona: Option<&Did>, selector: &str, did: Did) {
        self.resolved
            .borrow_mut()
            .insert((persona.cloned(), selector.to_owned()), did);
    }

    /// This client, which starts a daemon if it cannot connect to one. See
    /// PDD001, "Auto-start".
    ///
    /// After each failed connection, the client tests the instance lock. If
    /// the lock is free, no daemon exists, and the client starts one, unless
    /// another daemon holds the data lock of `data_dir`. If the instance lock
    /// is held, a daemon is on its way up or down, and the client only waits.
    /// Then it connects again, after a wait that grows each time. After
    /// [`START_DEADLINE`], the command fails with `unavailable`.
    ///
    /// A data lock that stays held for [`data_lock::RETRY`] while the
    /// instance lock stays free fails the command at once with `data_dir`. See
    /// PDD002, "The Client Finds an Overlap".
    pub fn auto_start(self, data_dir: &DataDir) -> Self {
        self.auto_start_with(data_dir, START_DEADLINE, auto_start::start_daemon)
    }

    /// This client, which runs the connect loop for `deadline` with the data
    /// directory `data_dir`, and starts a daemon with `start`.
    fn auto_start_with(
        mut self,
        data_dir: &DataDir,
        deadline: Duration,
        start: impl Fn() -> io::Result<()> + 'static,
    ) -> Self {
        self.auto_start = Some(AutoStart {
            data_dir: data_dir.clone(),
            deadline,
            start: Box::new(start),
        });
        self
    }

    /// Sends `GET` for `path` and reads the whole answer. A failed status is
    /// an answer too, not an error.
    #[tracing::instrument(name = "request", level = "debug", skip(self), fields(method = "GET"))]
    pub fn get(&self, path: &str) -> Result<Reply, ClientError> {
        self.get_with(path, None)
    }

    /// Sends `GET` for `path` as [`Client::get`] does, with `credential` as
    /// the value of the `Authorization` header. See PDD003, "The Credential".
    #[tracing::instrument(
        name = "request",
        level = "debug",
        skip(self, credential),
        fields(method = "GET")
    )]
    pub fn get_with_credential(&self, path: &str, credential: &str) -> Result<Reply, ClientError> {
        self.get_with(path, Some(credential))
    }

    /// Sends `DELETE` for `path` and reads the whole answer, as
    /// [`Client::get`] does.
    #[tracing::instrument(
        name = "request",
        level = "debug",
        skip(self),
        fields(method = "DELETE")
    )]
    pub fn delete(&self, path: &str) -> Result<Reply, ClientError> {
        self.empty(Method::DELETE, path, None)
    }

    /// Sends `GET` for `path`, with the `Authorization` `authorization` if
    /// there is one, and reads the whole answer.
    fn get_with(&self, path: &str, authorization: Option<&str>) -> Result<Reply, ClientError> {
        self.empty(Method::GET, path, authorization)
    }

    /// Sends `method` for `path` with no body, with the `Authorization`
    /// `authorization` if there is one, and reads the whole answer.
    fn empty(
        &self,
        method: Method,
        path: &str,
        authorization: Option<&str>,
    ) -> Result<Reply, ClientError> {
        self.runtime.block_on(async {
            let response = self
                .send(|| {
                    Some(request(
                        method.clone(),
                        path,
                        None,
                        authorization,
                        Either::Left(Either::Left(Empty::new())),
                    ))
                })
                .await?;
            Reply::read(response).await
        })
    }

    /// Sends `POST` for `path` with `body`, with the `Content-Type`
    /// `content_type`, and reads the whole answer. A failed status is an
    /// answer too, not an error. The client holds the body, so the connect
    /// loop sends it whole on each attempt.
    #[tracing::instrument(
        name = "request",
        level = "debug",
        skip(self, body),
        fields(method = "POST")
    )]
    pub fn post(&self, path: &str, content_type: &str, body: Bytes) -> Result<Reply, ClientError> {
        self.post_with(path, content_type, None, body)
    }

    /// Sends `POST` for `path` with `body` as [`Client::post`] does, with
    /// `credential` as the value of the `Authorization` header. See PDD003,
    /// "The Credential".
    #[tracing::instrument(
        name = "request",
        level = "debug",
        skip(self, credential, body),
        fields(method = "POST")
    )]
    pub fn post_with_credential(
        &self,
        path: &str,
        content_type: &str,
        credential: &str,
        body: Bytes,
    ) -> Result<Reply, ClientError> {
        self.post_with(path, content_type, Some(credential), body)
    }

    /// Sends `POST /api/sapling/open` with `body`, which names a domain, and
    /// `credential`, and takes the socket of the worker that the daemon hands
    /// over. A failed status is an answer, as for [`Client::post`]. See
    /// PDD007, "Open", and the route `open` of the daemon.
    ///
    /// After the `101`, the client sends one byte, to say that it reads no
    /// more as HTTP, and then takes one byte with the descriptor of the
    /// socket.
    #[tracing::instrument(name = "request", level = "debug", skip(self, credential, body))]
    pub fn open(&self, credential: &str, body: Bytes) -> Result<Opened, ClientError> {
        let wait = self.answer_wait.get();
        self.answer_wait.set(wait.max(OPEN_WAIT));
        let opened = self.open_waiting(credential, body);
        self.answer_wait.set(wait);
        opened
    }

    /// Runs `run` with this client, which waits at least `wait` for the head
    /// of each answer meanwhile, as [`Client::open`] does: for a command
    /// whose daemon works long before it answers, such as an adoption, which
    /// runs a shadow boot.
    pub fn waiting_at_least<T>(&self, wait: Duration, run: impl FnOnce(&Self) -> T) -> T {
        let before = self.answer_wait.get();
        self.answer_wait.set(before.max(wait));
        let ran = run(self);
        self.answer_wait.set(before);
        ran
    }

    /// Sends the open of [`Client::open`], with the answer wait that it set.
    fn open_waiting(&self, credential: &str, body: Bytes) -> Result<Opened, ClientError> {
        self.runtime.block_on(async {
            let response = self
                .send(|| {
                    let request = request(
                        Method::POST,
                        OPEN,
                        Some("application/json"),
                        Some(credential),
                        Either::Left(Either::Right(Full::new(body.clone()))),
                    );
                    Some(request.map(|mut request| {
                        let headers = request.headers_mut();
                        headers.insert(CONNECTION, HeaderValue::from_static("upgrade"));
                        headers.insert(UPGRADE, HeaderValue::from_static(OPEN_PROTOCOL));
                        request
                    }))
                })
                .await?;
            if response.status() != hyper::StatusCode::SWITCHING_PROTOCOLS {
                return Reply::read(response).await.map(Opened::Refused);
            }
            let handover = |detail: String| {
                ClientError::Internal(format!("the daemon did not hand over a socket: {detail}"))
            };
            let upgraded = hyper::upgrade::on(response)
                .await
                .map_err(|error| handover(Chain(&error).to_string()))?;
            let parts = upgraded
                .downcast::<TokioIo<Socket>>()
                .map_err(|_| handover("the connection is not the socket of this client".into()))?;
            let mut stream = parts.io.into_inner().stream;
            tokio::io::AsyncWriteExt::write_all(&mut stream, &[0])
                .await
                .map_err(|error| handover(error.to_string()))?;
            let fd = receive_fd(&stream)
                .await
                .map_err(|error| handover(error.to_string()))?;
            let worker = std::os::unix::net::UnixStream::from(fd);
            worker
                .set_nonblocking(true)
                .and_then(|()| UnixStream::from_std(worker))
                .map(Opened::Socket)
                .map_err(|error| handover(error.to_string()))
        })
    }

    /// Sends one request for `path` with `body` on `worker`, the socket of a
    /// worker that [`Client::open`] gave, and reads the whole answer. The
    /// worker serves HTTP/1.1. A failed status is an answer, as for
    /// [`Client::post`]. See PDD007, "Open".
    pub fn on_worker(
        &self,
        worker: UnixStream,
        method: Method,
        path: &str,
        content_type: Option<&str>,
        body: Bytes,
    ) -> Result<Reply, ClientError> {
        self.runtime.block_on(async {
            let request = request(
                method,
                path,
                content_type,
                None,
                Either::Left(Either::Right(Full::new(body))),
            )?;
            let response = self.exchange_worker(worker, request).await?;
            Reply::read(response).await
        })
    }

    /// Sends one request of `method` for `path` with `headers` on `worker`,
    /// the socket of a worker, with the bytes of `input` as its body if there
    /// is one, and writes the body of a successful answer to `output` as it
    /// arrives. Neither body is held whole. A failed status is an answer,
    /// and its body goes to no output. See PDD014, "The Commands".
    ///
    /// `input` is read on a thread of its own, as for
    /// [`Client::post_stream`]. A failure to read it is an
    /// [`ClientError::Io`] error, whatever else failed after it. A body of
    /// the answer that breaks off after its head is [`Answered::Broken`],
    /// once the bytes before the break went to `output`.
    pub fn on_worker_stream(
        &self,
        worker: UnixStream,
        method: Method,
        path: &str,
        headers: &[(&str, HeaderValue)],
        input: Option<Box<dyn Read + Send>>,
        output: &mut impl Write,
    ) -> Result<Answered, ClientError> {
        let input = input.map(Input::new);
        let result = self.runtime.block_on(async {
            let body = match &input {
                Some(input) => Either::Right(input.body().ok_or_else(|| {
                    ClientError::Internal("the input of the request was taken".into())
                })?),
                None => Either::Left(Either::Left(Empty::new())),
            };
            let mut request = request(method, path, None, None, body)?;
            for (name, value) in headers {
                let name =
                    hyper::header::HeaderName::from_bytes(name.as_bytes()).map_err(|error| {
                        ClientError::Internal(format!("cannot build the request: {error}"))
                    })?;
                request.headers_mut().insert(name, value.clone());
            }
            let response = self.exchange_worker(worker, request).await?;
            if !response.status().is_success() {
                return Reply::read(response).await.map(Answered::Refused);
            }
            let (head, mut body) = response.into_parts();
            while let Some(frame) = body.frame().await {
                let frame = match frame {
                    Ok(frame) => frame,
                    Err(error) => {
                        output.flush().map_err(stdout_error)?;
                        return Ok(Answered::Broken {
                            cause: Chain(&error).to_string(),
                        });
                    }
                };
                if let Ok(chunk) = frame.into_data() {
                    output.write_all(&chunk).map_err(stdout_error)?;
                }
            }
            output.flush().map_err(stdout_error)?;
            Ok(Answered::Done {
                headers: head.headers,
            })
        });
        if let Some(error) = input.as_ref().and_then(Input::failure) {
            return Err(ClientError::Io(format!("cannot read the input: {error}")));
        }
        result
    }

    /// Sends `request` on `worker`, the socket of a worker, on a connection of
    /// its own, and returns the head of the answer. A worker answers in its
    /// own time, as a create waits for the daemon, so no answer wait applies.
    async fn exchange_worker(
        &self,
        worker: UnixStream,
        request: Request<RequestBody>,
    ) -> Result<Response<Incoming>, ClientError> {
        let failed = |error: hyper::Error| {
            ClientError::Internal(format!(
                "the request to the worker failed: {}",
                Chain(&error)
            ))
        };
        let (mut sender, connection) = http1::handshake(TokioIo::new(Socket::new(worker)))
            .await
            .map_err(failed)?;
        tokio::spawn(
            async move {
                if let Err(error) = connection.await {
                    tracing::debug!(error = %Chain(&error), "the connection to the worker failed");
                }
            }
            .in_current_span(),
        );
        sender.send_request(request).await.map_err(failed)
    }

    /// Runs `future` to its end on the runtime of this client, such as the
    /// signature of a call. See `call`.
    pub fn block_on<F: Future>(&self, future: F) -> F::Output {
        self.runtime.block_on(future)
    }

    /// Sends `POST` for `path` with `body`, with the `Authorization`
    /// `authorization` if there is one, and reads the whole answer.
    fn post_with(
        &self,
        path: &str,
        content_type: &str,
        authorization: Option<&str>,
        body: Bytes,
    ) -> Result<Reply, ClientError> {
        self.runtime.block_on(async {
            let response = self
                .send(|| {
                    Some(request(
                        Method::POST,
                        path,
                        Some(content_type),
                        authorization,
                        Either::Left(Either::Right(Full::new(body.clone()))),
                    ))
                })
                .await?;
            Reply::read(response).await
        })
    }

    /// Sends `POST` for `path` with the bytes of `input` as the body, with the
    /// `Content-Type` `content_type`, and writes the body of a successful
    /// answer to `output` as it arrives. Neither body is held whole.
    /// `input` and `output` stand for standard input and standard output,
    /// which the messages of the errors name.
    ///
    /// `input` is read on a thread of its own, so a read that blocks, as one
    /// from a terminal does, never holds up the answer. A request takes the
    /// bytes only once it is connected, so the connect loop loses none of
    /// them. A failure to read `input` breaks off the request, and is an
    /// [`ClientError::Io`] error whatever else failed after it.
    #[tracing::instrument(
        name = "request",
        level = "debug",
        skip(self, input, output),
        fields(method = "POST")
    )]
    pub fn post_stream(
        &self,
        path: &str,
        content_type: &str,
        input: impl Read + Send + 'static,
        output: &mut impl Write,
    ) -> Result<Streamed, ClientError> {
        let input = Input::new(input);
        let result = self.runtime.block_on(async {
            let build = || {
                let body = input.body()?;
                Some(request(
                    Method::POST,
                    path,
                    Some(content_type),
                    None,
                    Either::Right(body),
                ))
            };
            let response = self.send(build).await?;
            if !response.status().is_success() {
                return Reply::read(response).await.map(Streamed::Refused);
            }
            let mut body = response.into_body();
            while let Some(frame) = body.frame().await {
                if let Ok(chunk) = frame.map_err(unfinished)?.into_data() {
                    output.write_all(&chunk).map_err(stdout_error)?;
                }
            }
            output.flush().map_err(stdout_error)?;
            Ok(Streamed::Done)
        });
        if let Some(error) = input.failure() {
            return Err(ClientError::Io(format!(
                "cannot read standard input: {error}"
            )));
        }
        result
    }

    /// Sends `GET` for `path` to `worker`, the socket of a worker, and asks
    /// for a stream of server-sent events, as the read of a subscription
    /// does. See PDD003, "Subscriptions".
    ///
    /// Gives the data of each event of a successful answer to `event` as it
    /// arrives, until `event` breaks with a value, the stream ends, or
    /// `interrupt` fires. A failed status is an answer, and its body goes to
    /// no event. `interrupt` also covers the connection and the connect loop,
    /// so a person can stop a command that waits for a daemon.
    #[tracing::instrument(
        name = "request",
        level = "debug",
        skip(self, worker, interrupt, event),
        fields(method = "GET")
    )]
    pub fn get_events<T>(
        &self,
        path: &str,
        worker: UnixStream,
        interrupt: &mut Signal,
        mut event: impl FnMut(String) -> ControlFlow<T>,
    ) -> Result<Subscribed<T>, ClientError> {
        self.runtime.block_on(async {
            let stream = async {
                let build = |credential: Option<&str>| {
                    let request = request(
                        Method::GET,
                        path,
                        None,
                        credential,
                        Either::Left(Either::Right(Full::new(Bytes::new()))),
                    );
                    request.map(|mut request| {
                        request
                            .headers_mut()
                            .insert(ACCEPT, HeaderValue::from_static(EVENT_STREAM));
                        request
                    })
                };
                let response = self.exchange_worker(worker, build(None)?).await?;
                if !response.status().is_success() {
                    return Reply::read(response).await.map(Subscribed::Refused);
                }
                let mut events = sse::Events::default();
                let mut body = response.into_body();
                while let Some(frame) = body.frame().await {
                    let frame = match frame {
                        Ok(frame) => frame,
                        Err(error) => {
                            return Ok(Subscribed::Ended(Some(Chain(&error).to_string())));
                        }
                    };
                    let Ok(chunk) = frame.into_data() else {
                        continue;
                    };
                    for data in events.push(&chunk) {
                        if let ControlFlow::Break(value) = event(data) {
                            return Ok(Subscribed::Stopped(value));
                        }
                    }
                }
                Ok(Subscribed::Ended(None))
            };
            tokio::select! {
                result = stream => result,
                _ = interrupt.recv() => Ok(Subscribed::Interrupted),
            }
        })
    }

    /// A listener for `SIGINT` on the runtime of this client. A `SIGINT` from
    /// now on no longer ends the process: [`Client::get_events`] reports it.
    /// One that arrives while no request listens waits for the next.
    pub fn interrupt(&self) -> Result<Signal, ClientError> {
        let _runtime = self.runtime.enter();
        signal(SignalKind::interrupt())
            .map_err(|error| ClientError::Internal(format!("cannot listen for SIGINT: {error}")))
    }

    /// Whether the connect loop of this client started a daemon. Another
    /// client can start a daemon at the same time, and the daemon that answers
    /// can be the one that it started.
    pub fn started(&self) -> bool {
        self.started.get()
    }

    /// Stops the auto-start of this client: from now on, a failed connection
    /// is the answer, as with `--expect-daemon`.
    pub fn stop_auto_start(&mut self) {
        self.auto_start = None;
    }

    /// Sends the request that `request` builds, and returns the head of the
    /// answer. If the connection fails and this client does auto-start, it
    /// runs the connect loop of PDD001, and builds the request again for each
    /// attempt. `request` gives `None` if the request cannot be sent again.
    async fn send(
        &self,
        mut request: impl FnMut() -> Option<Result<Request<RequestBody>, ClientError>>,
    ) -> Result<Response<Incoming>, ClientError> {
        let started = Instant::now();
        let mut backoff = FIRST_BACKOFF;
        let mut failed = None;
        let mut starts = 0;
        let mut held_since = HeldSince::default();
        loop {
            let Some(attempt) = request() else {
                return Err(failed.unwrap_or_else(|| {
                    ClientError::Internal("the request cannot be sent".into())
                }));
            };
            let error = match self.send_once(attempt?).await {
                Err(error @ ClientError::Unavailable { .. }) => error,
                answered => return answered,
            };
            tracing::debug!(%error, "cannot reach the daemon");
            // Without auto-start, as with `--expect-daemon`, one failed
            // connection is the answer.
            let Some(auto_start) = &self.auto_start else {
                return Err(error);
            };
            let found = if !auto_start::lock_is_free(&self.runtime_dir).map_err(lock_error)? {
                Found::InstanceHeld
            } else if auto_start::data_lock_is_held(&auto_start.data_dir)
                .map_err(data_lock_error)?
            {
                Found::DataHeld
            } else {
                Found::Free
            };
            if held_since.pass(found, Instant::now()) {
                return Err(ClientError::Overlap {
                    runtime_dir: self.runtime_dir.path().to_path_buf(),
                    taken: Box::new(auto_start::data_dir_taken(&auto_start.data_dir)),
                });
            }
            match found {
                Found::InstanceHeld => {
                    tracing::debug!("the instance lock is held; waiting for its daemon");
                }
                Found::DataHeld => tracing::debug!("the data lock is held; starting no daemon"),
                Found::Free => {
                    (auto_start.start)().map_err(|error| {
                        ClientError::Internal(format!("cannot start a daemon: {error}"))
                    })?;
                    starts += 1;
                    self.started.set(true);
                    tracing::debug!(runtime_dir = %self.runtime_dir.path().display(), "started a daemon");
                }
            }
            if started.elapsed() > auto_start.deadline {
                let ClientError::Unavailable { cause, .. } = error else {
                    unreachable!("only a failed connection is tried again");
                };
                let lock = match found {
                    Found::Free => LockSeen::Free { starts },
                    Found::InstanceHeld => LockSeen::Held {
                        pid: auto_start::lock_holder(&self.runtime_dir),
                    },
                    Found::DataHeld => LockSeen::DataHeld(Box::new(auto_start::data_dir_taken(
                        &auto_start.data_dir,
                    ))),
                };
                return Err(ClientError::NoneAvailable {
                    runtime_dir: self.runtime_dir.path().to_path_buf(),
                    socket: self.socket.clone(),
                    waited: auto_start.deadline,
                    cause,
                    lock,
                });
            }
            tracing::debug!(?backoff, "connecting again");
            tokio::time::sleep(backoff).await;
            backoff = (backoff * 2).min(LAST_BACKOFF);
            failed = Some(error);
        }
    }

    /// Sends `request` once, and waits for the head of the answer for at most
    /// the answer wait.
    ///
    /// Every request passes here, and so does the head of every answer, before
    /// its body is read. So this is where the client checks the build of the
    /// daemon.
    async fn send_once(
        &self,
        request: Request<RequestBody>,
    ) -> Result<Response<Incoming>, ClientError> {
        let wait = self.answer_wait.get();
        match tokio::time::timeout(wait, self.exchange(request)).await {
            Ok(Ok(response)) => {
                tracing::debug!(status = %response.status(), "the daemon answered");
                self.check_build(response.headers());
                Ok(response)
            }
            Ok(Err(error)) => Err(error),
            Err(_) => Err(ClientError::NoAnswer {
                socket: self.socket.clone(),
                waited: wait,
            }),
        }
    }

    /// Connects to the socket, sends `request` on a connection of its own, and
    /// returns the head of the answer.
    ///
    /// The connection runs on a task of its own, which ends with the answer,
    /// or with the runtime of the client. A daemon never redirects, so the
    /// client follows no redirect: a redirect would lead back into the same
    /// socket, and it is the answer that it is.
    async fn exchange(
        &self,
        request: Request<RequestBody>,
    ) -> Result<Response<Incoming>, ClientError> {
        let stream = UnixStream::connect(&self.socket)
            .await
            .map_err(|error| self.connect_error(&error))?;
        let (mut sender, connection) = http1::handshake(TokioIo::new(Socket::new(stream)))
            .await
            .map_err(request_failed)?;
        tokio::spawn(
            async move {
                // Upgrades are on, for `open`. See `Client::open`.
                if let Err(error) = connection.with_upgrades().await {
                    tracing::debug!(error = %Chain(&error), "the connection to the daemon failed");
                }
            }
            .in_current_span(),
        );
        sender.send_request(request).await.map_err(request_failed)
    }

    /// Warns if the answer comes from another build of the daemon, once for
    /// this client.
    ///
    /// A failed write of the warning is ignored. The warning is advice, and
    /// the request goes on to its own result and exit code without it.
    fn check_build(&self, headers: &HeaderMap) {
        if self.warned.get() {
            return;
        }
        if let Some(warning) = build_warning(headers, BUILD_ID) {
            self.warned.set(true);
            let mut warnings = self.warnings.borrow_mut();
            let _ = writeln!(warnings, "{warning}");
            let _ = warnings.flush();
        }
    }

    /// Classifies a failed connection to the socket.
    fn connect_error(&self, error: &io::Error) -> ClientError {
        // No socket, or no listener on it, is the plain case of no daemon.
        let no_daemon = matches!(
            error.kind(),
            io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
        );
        ClientError::Unavailable {
            runtime_dir: self.runtime_dir.path().to_path_buf(),
            socket: self.socket.clone(),
            cause: (!no_daemon).then(|| error.to_string()),
            taken: None,
        }
    }
}

/// The body of a request: none, bytes that the client holds, or the bytes of
/// an input.
type RequestBody = Either<Either<Empty<Bytes>, Full<Bytes>>, InputBody>;

/// A request for `path` with `body`, and the `Content-Type` `content_type` and
/// the `Authorization` `authorization` if there are.
fn request(
    method: Method,
    path: &str,
    content_type: Option<&str>,
    authorization: Option<&str>,
    body: RequestBody,
) -> Result<Request<RequestBody>, ClientError> {
    let mut request = Request::builder()
        .method(method)
        .uri(path)
        .header(HOST, HOST_NAME);
    if let Some(content_type) = content_type {
        request = request.header(CONTENT_TYPE, content_type);
    }
    if let Some(authorization) = authorization {
        request = request.header(AUTHORIZATION, authorization);
    }
    request
        .body(body)
        .map_err(|error| ClientError::Internal(format!("cannot build the request: {error}")))
}

/// The open route of the daemon. See [`Client::open`].
const OPEN: &str = "/api/sapling/open";

/// The protocol of the upgrade of an open, which names the hand over of a
/// socket.
const OPEN_PROTOCOL: &str = "sapling-socket";

/// What an open gives: the socket of a worker, or the refusal of the daemon.
pub enum Opened {
    /// The socket of the worker, which serves HTTP/1.1. It belongs to the
    /// runtime of this client.
    Socket(UnixStream),
    /// The answer of the daemon, which handed over no socket.
    Refused(Reply),
}

/// Takes one byte from `stream`, with the descriptor that it carries as
/// `SCM_RIGHTS`.
async fn receive_fd(stream: &UnixStream) -> io::Result<std::os::fd::OwnedFd> {
    use std::mem::MaybeUninit;

    use rustix::net::{RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags};

    loop {
        stream.readable().await?;
        let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
        let mut control = RecvAncillaryBuffer::new(&mut space);
        let mut byte = [0_u8; 1];
        let received = stream.try_io(tokio::io::Interest::READABLE, || {
            let mut iov = [io::IoSliceMut::new(&mut byte)];
            Ok(rustix::net::recvmsg(
                stream,
                &mut iov,
                &mut control,
                RecvFlags::empty(),
            )?)
        });
        match received {
            Ok(received) if received.bytes == 0 => {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            Ok(_) => {
                for message in control.drain() {
                    if let RecvAncillaryMessage::ScmRights(mut fds) = message
                        && let Some(fd) = fds.next()
                    {
                        let flags = rustix::io::fcntl_getfd(&fd)?;
                        rustix::io::fcntl_setfd(&fd, flags | rustix::io::FdFlags::CLOEXEC)?;
                        return Ok(fd);
                    }
                }
                return Err(io::Error::other("the byte carried no descriptor"));
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
            Err(error) => return Err(error),
        }
    }
}

/// The error for a request that failed after the client connected, before the
/// head of the answer.
fn request_failed(error: hyper::Error) -> ClientError {
    ClientError::Internal(format!(
        "the request to the daemon failed: {}",
        Chain(&error)
    ))
}

/// The socket of one request.
///
/// A daemon can answer before it reads the whole body of a request, and close
/// the connection, as it does when it refuses a request early. The rest of
/// the body then fails to send with `EPIPE`, while the answer waits to be
/// read. So a write that finds the connection closed does not fail the
/// request. The socket takes no more bytes from then on, and the client reads
/// the answer. If no answer comes, the read ends early, and the request fails
/// on that.
struct Socket {
    stream: UnixStream,
    /// Whether the daemon closed the connection to the writes of the client.
    closed: bool,
}

impl Socket {
    fn new(stream: UnixStream) -> Self {
        Self {
            stream,
            closed: false,
        }
    }

    /// Makes a write that found the connection closed wait forever, and so
    /// take no more of the body. The reads go on, and end the request.
    fn written(&mut self, written: Poll<io::Result<usize>>) -> Poll<io::Result<usize>> {
        match written {
            Poll::Ready(Err(error))
                if matches!(
                    error.kind(),
                    io::ErrorKind::BrokenPipe | io::ErrorKind::ConnectionReset
                ) =>
            {
                tracing::debug!(%error, "the daemon closed the connection before it read the whole request");
                self.closed = true;
                Poll::Pending
            }
            written => written,
        }
    }
}

impl AsyncRead for Socket {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().stream).poll_read(cx, buf)
    }
}

impl AsyncWrite for Socket {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        if this.closed {
            return Poll::Pending;
        }
        let written = Pin::new(&mut this.stream).poll_write(cx, buf);
        this.written(written)
    }

    fn poll_write_vectored(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[io::IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        if this.closed {
            return Poll::Pending;
        }
        let written = Pin::new(&mut this.stream).poll_write_vectored(cx, bufs);
        this.written(written)
    }

    fn is_write_vectored(&self) -> bool {
        self.stream.is_write_vectored()
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        if this.closed {
            return Poll::Pending;
        }
        Pin::new(&mut this.stream).poll_flush(cx)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        if this.closed {
            return Poll::Ready(Ok(()));
        }
        Pin::new(&mut this.stream).poll_shutdown(cx)
    }
}

/// The warning for an answer whose `X-Sapling-Build` differs from `client`,
/// the build id of the client. An answer without the header gets none, since
/// it names no build to compare.
fn build_warning(headers: &HeaderMap, client: &str) -> Option<String> {
    let daemon = headers.get(BUILD_HEADER)?;
    let daemon = String::from_utf8_lossy(daemon.as_bytes());
    (daemon != client).then(|| {
        format!(
            "warning: daemon is build {daemon}, this client is build {client}.\n\
             Restart the daemon to update it: sapling daemon stop"
        )
    })
}

/// What one pass of the connect loop found of the locks.
#[derive(Debug, Clone, Copy)]
enum Found {
    /// Both locks were free, so the client started a daemon.
    Free,
    /// The instance lock was held.
    InstanceHeld,
    /// The instance lock was free, and the data lock was held.
    DataHeld,
}

/// Since when the connect loop has found the data lock held while the
/// instance lock was free, without a break. See PDD002, "The Client Finds an
/// Overlap".
///
/// A daemon that crashed can hold the data lock for a short time after it
/// released the instance lock. A daemon of another runtime directory holds it
/// for good. So only a data lock that stays held for [`data_lock::RETRY`] is
/// an overlap.
#[derive(Debug, Default)]
struct HeldSince(Option<Instant>);

impl HeldSince {
    /// Counts one pass of the connect loop, which found `found` at `now`.
    /// Returns whether the data lock has now been held for
    /// [`data_lock::RETRY`] while the instance lock was free. A pass that
    /// finds the instance lock held, or both locks free, starts the count
    /// again.
    fn pass(&mut self, found: Found, now: Instant) -> bool {
        match found {
            Found::DataHeld => {
                let since = *self.0.get_or_insert(now);
                now.duration_since(since) >= data_lock::RETRY
            }
            Found::InstanceHeld | Found::Free => {
                self.0 = None;
                false
            }
        }
    }
}

/// What the connect loop found of the locks when its deadline passed. It
/// tells a daemon that cannot start from one that holds the instance lock but
/// does not listen, and from one of another runtime directory that holds the
/// data lock.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LockSeen {
    /// The instance lock was free after the client started `starts` daemons.
    Free { starts: usize },
    /// A process held the instance lock. `pid` is its process id, if it is
    /// confirmed.
    Held { pid: Option<u32> },
    /// The instance lock was free, and another daemon held the data lock,
    /// for less than [`data_lock::RETRY`].
    DataHeld(Box<Taken>),
}

impl fmt::Display for LockSeen {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Free { starts: 1 } => f.write_str(
                "the instance lock stayed free after 1 daemon start; \
                 run `sapling daemon start` to see why it does not start",
            ),
            Self::Free { starts } => write!(
                f,
                "the instance lock stayed free after {starts} daemon starts; \
                 run `sapling daemon start` to see why it does not start"
            ),
            Self::Held { pid: Some(pid) } => {
                write!(f, "the instance lock is held by pid {pid}")
            }
            Self::Held { pid: None } => f.write_str("the instance lock is held"),
            Self::DataHeld(taken) => write!(f, "the instance lock is free, but {taken}"),
        }
    }
}

/// The error for an instance lock that the connect loop could not test.
fn lock_error(error: LockError) -> ClientError {
    match error {
        LockError::RuntimeDir(error) => ClientError::RuntimeDir(error.to_string()),
        error => ClientError::Io(format!("cannot test the instance lock: {error}")),
    }
}

/// The error for a data lock that the connect loop could not test.
fn data_lock_error(error: DataLockError) -> ClientError {
    match error {
        DataLockError::DataDir(error) => ClientError::DataDir(error.to_string()),
        error => ClientError::Io(format!("cannot test the data lock: {error}")),
    }
}

/// The outcome of [`Client::post_stream`] when the daemon answered.
#[derive(Debug)]
pub enum Streamed {
    /// The answer was a success, and its whole body went to the output.
    Done,
    /// The answer had a failed status. Its body did not go to the output.
    Refused(Reply),
}

/// The outcome of [`Client::on_worker_stream`] when the worker answered.
#[derive(Debug)]
pub enum Answered {
    /// The answer was a success, and its whole body went to the output.
    Done { headers: hyper::HeaderMap },
    /// The answer had a failed status. Its body did not go to the output.
    Refused(Reply),
    /// The body of a successful answer broke off, after the bytes before the
    /// break went to the output.
    Broken { cause: String },
}

/// The outcome of [`Client::get_events`] when the daemon answered, or the
/// person interrupted it.
#[derive(Debug)]
pub enum Subscribed<T> {
    /// The answer had a failed status. Its body went to no event.
    Refused(Reply),
    /// The handler of the events broke with this value.
    Stopped(T),
    /// The stream ended before the handler broke. `Some` holds the cause of a
    /// stream that broke off, as when the daemon crashes.
    Ended(Option<String>),
    /// `SIGINT` arrived.
    Interrupted,
}

/// The chunks of a streamed input, as a thread reads them.
type Chunks = mpsc::Receiver<io::Result<Bytes>>;

/// The input of a streamed request, such as standard input. A thread reads it
/// a chunk at a time from the start. A body takes the chunks only when the
/// client is connected and sends the body. So a request that fails to
/// connect leaves every chunk to the next attempt.
struct Input {
    chunks: Arc<Mutex<Option<Chunks>>>,
    failure: Arc<Mutex<Option<io::Error>>>,
}

impl Input {
    /// Starts a thread that reads `input` to its end.
    ///
    /// The thread reads ahead of the body by at most [`CHUNKS_AHEAD`] chunks.
    /// It stops when the chunks are dropped, after the read that it has under
    /// way. A read that never returns leaves the thread blocked, which ends
    /// with the process.
    fn new(mut input: impl Read + Send + 'static) -> Self {
        let (sender, chunks) = mpsc::channel(CHUNKS_AHEAD);
        let failure = Arc::new(Mutex::new(None));
        let failed = Arc::clone(&failure);
        std::thread::spawn(move || {
            loop {
                let mut chunk = vec![0; CHUNK];
                let n = match input.read(&mut chunk) {
                    Ok(0) => return,
                    Ok(n) => n,
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                    Err(error) => {
                        // The failure is kept before the body fails, so the
                        // client finds it however the request then ends.
                        let body_error = io::Error::new(error.kind(), error.to_string());
                        *lock(&failed) = Some(error);
                        let _ = sender.blocking_send(Err(body_error));
                        return;
                    }
                };
                chunk.truncate(n);
                if sender.blocking_send(Ok(Bytes::from(chunk))).is_err() {
                    return;
                }
            }
        });
        Self {
            chunks: Arc::new(Mutex::new(Some(chunks))),
            failure,
        }
    }

    /// A body of the bytes of the input, or `None` if a body took the chunks
    /// already.
    fn body(&self) -> Option<InputBody> {
        lock(&self.chunks).is_some().then(|| InputBody {
            input: Arc::clone(&self.chunks),
            chunks: None,
        })
    }

    /// The failure to read the input, if a read failed.
    fn failure(&self) -> Option<io::Error> {
        lock(&self.failure).take()
    }
}

/// Locks `mutex`, also after a thread panicked while it held it.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|p| p.into_inner())
}

/// A request body of the chunks of an [`Input`]. It takes the chunks from the
/// input when it is first polled.
struct InputBody {
    input: Arc<Mutex<Option<Chunks>>>,
    chunks: Option<Chunks>,
}

impl http_body::Body for InputBody {
    type Data = Bytes;
    type Error = io::Error;

    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, io::Error>>> {
        let this = self.get_mut();
        let chunks = match &mut this.chunks {
            Some(chunks) => chunks,
            None => {
                let Some(chunks) = lock(&this.input).take() else {
                    return Poll::Ready(Some(Err(io::Error::other(
                        "another request took the input already",
                    ))));
                };
                this.chunks.insert(chunks)
            }
        };
        chunks
            .poll_recv(cx)
            .map(|chunk| chunk.map(|chunk| chunk.map(Frame::data)))
    }
}

/// The error for an answer whose body broke off.
fn unfinished(error: hyper::Error) -> ClientError {
    ClientError::Internal(format!(
        "the daemon did not finish its answer: {}",
        Chain(&error)
    ))
}

/// The error for a failed write to standard output. A reader that closed its
/// end, as `head` does once it has read enough, is not a failure.
fn stdout_error(error: io::Error) -> ClientError {
    WriteError::from(error).into()
}

/// Renders an error with each of its sources, as `a: b: c`.
struct Chain<'a>(&'a (dyn std::error::Error + 'static));

impl fmt::Display for Chain<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)?;
        let mut source = self.0.source();
        while let Some(error) = source {
            write!(f, ": {error}")?;
            source = error.source();
        }
        Ok(())
    }
}

/// The whole answer of the daemon to one request.
#[derive(Debug)]
pub struct Reply {
    pub status: StatusCode,
    pub body: Vec<u8>,
}

impl Reply {
    /// Reads the whole body of `response`.
    async fn read(response: Response<Incoming>) -> Result<Self, ClientError> {
        let status = response.status();
        let body = response
            .into_body()
            .collect()
            .await
            .map_err(unfinished)?
            .to_bytes();
        Ok(Self {
            status,
            body: body.into(),
        })
    }

    /// The `code` of the error of the answer, if its body is an error in the
    /// envelope with one.
    pub fn code(&self) -> Option<String> {
        let body: serde_json::Value = serde_json::from_slice(&self.body).ok()?;
        body["error"]["code"].as_str().map(str::to_owned)
    }

    /// The exit code for the status of the answer.
    pub fn exit(&self) -> Exit {
        if self.status.is_success() {
            Exit::Success
        } else if self.status.is_client_error() {
            Exit::Refused
        } else {
            Exit::Internal
        }
    }

    /// Reports an answer with a failed status for the command `name`, and
    /// returns the exit code. With `json`, the body goes to standard output
    /// unchanged. Otherwise, or if standard output fails with anything but a
    /// closed reader, the message of the envelope goes to standard error.
    ///
    /// A reader that closed standard output does not make the refusal a
    /// success. See [`output::stdout_closed`].
    pub fn refused(&self, name: &str, json: bool) -> Exit {
        self.refused_with(name, json, self.exit())
    }

    /// Reports this failed answer as [`Reply::refused`] does, and exits with
    /// `exit` instead of the code of its status.
    pub fn refused_with(&self, name: &str, json: bool, exit: Exit) -> Exit {
        if !json {
            diagnose!("sapling {name}: {}", self.message());
            return exit;
        }
        let written = print_body(&self.body);
        if matches!(written, Err(WriteError::Failed(_))) {
            diagnose!("sapling {name}: {}", self.message());
        }
        output::finish(&format!("sapling {name}"), exit, written)
    }

    /// The message of a failed answer: the kind and the message of its
    /// envelope, or the status and the text of the body if it has none. A
    /// message can carry text that a peer wrote, so each line of it shows
    /// each control character as [`output::escape`] does.
    fn message(&self) -> String {
        self.raw_message()
            .split('\n')
            .map(output::escape)
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// The message of a failed answer, as the daemon gave it.
    fn raw_message(&self) -> String {
        let error = serde_json::from_slice::<Value>(&self.body)
            .ok()
            .and_then(|body| body.get("error").cloned());
        let kind = error.as_ref().and_then(|error| error["kind"].as_str());
        let message = error.as_ref().and_then(|error| error["message"].as_str());
        match (kind, message) {
            (Some(kind), Some(message)) => {
                format!("the daemon answered {}: {kind}: {message}", self.status)
            }
            _ => {
                let text = String::from_utf8_lossy(&self.body);
                let text = text.trim();
                if text.is_empty() {
                    format!("the daemon answered {}", self.status)
                } else {
                    format!("the daemon answered {}: {text}", self.status)
                }
            }
        }
    }
}

/// `path` with a query string of `pairs`, each name and value
/// percent-encoded, as the daemon decodes them. A selector such as `ana#2doK`
/// travels as `ana%232doK`: a bare `#` would start the fragment of the URL, and
/// the daemon would never get what follows it. See PDD002, "Selectors".
#[cfg(test)]
pub fn with_query(path: &str, pairs: &[(&str, &str)]) -> String {
    let query = form_urlencoded::Serializer::new(String::new())
        .extend_pairs(pairs)
        .finish();
    format!("{path}?{query}")
}

/// Writes a response body to standard output unchanged, and ends the line if
/// the body does not, so that the prompt of a shell starts on a line of its
/// own.
pub fn print_body(body: &[u8]) -> Result<(), WriteError> {
    if body.ends_with(b"\n") {
        output::print(body)
    } else {
        output::print(&[body, b"\n"].concat())
    }
}

/// Reports `error` for the command `name`, and returns the exit code. With
/// `json`, the error goes to standard output in the Tonk envelope. Otherwise,
/// or if standard output fails with anything but a closed reader, it goes to
/// standard error. See [`output::error`].
///
/// A reader that closed standard output gets no report.
pub fn fail(name: &str, json: bool, error: &ClientError) -> Exit {
    if matches!(error, ClientError::StdoutClosed) {
        return error.exit();
    }
    output::error(name, json, error.kind(), &error.to_string(), error.exit())
}

/// A failure of a client command before the daemon answered, or of the
/// client itself.
#[derive(Debug)]
pub enum ClientError {
    /// The client could not connect to a daemon.
    Unavailable {
        runtime_dir: PathBuf,
        socket: PathBuf,
        /// Why the connection failed, when the cause is not simply that no
        /// socket or no listener exists.
        cause: Option<String>,
        /// The data directory, if `sapling status` found that another daemon
        /// holds its data lock. See [`ClientError::with_data_dir`].
        taken: Option<Box<Taken>>,
    },
    /// The daemon accepted the connection, but did not answer in time.
    NoAnswer { socket: PathBuf, waited: Duration },
    /// With auto-start, no daemon became available before the deadline.
    NoneAvailable {
        runtime_dir: PathBuf,
        socket: PathBuf,
        waited: Duration,
        /// Why the last connection failed, when the cause is not simply that
        /// no socket or no listener exists.
        cause: Option<String>,
        /// What the last test of the locks found.
        lock: LockSeen,
    },
    /// With auto-start, the data lock stayed held for [`data_lock::RETRY`]
    /// while the instance lock of `runtime_dir` stayed free: a daemon of
    /// another runtime directory owns the data directory.
    Overlap {
        runtime_dir: PathBuf,
        taken: Box<Taken>,
    },
    /// The runtime directory failed its check.
    RuntimeDir(String),
    /// The data directory failed its check.
    DataDir(String),
    /// A local IO failure, such as a write to standard output.
    Io(String),
    /// The reader of standard output closed its end while the command wrote
    /// its result. The command ends quietly, as a Unix filter does when the
    /// rest of its pipe is done. A failure whose report meets a closed reader
    /// keeps its own code instead; see [`output::finish`].
    StdoutClosed,
    /// The client failed, or the daemon broke off its answer.
    Internal(String),
}

impl ClientError {
    /// The exit code of the command for this error.
    pub fn exit(&self) -> Exit {
        match self {
            Self::Unavailable { .. } | Self::NoAnswer { .. } | Self::NoneAvailable { .. } => {
                Exit::Unavailable
            }
            Self::Overlap { .. } | Self::RuntimeDir(_) | Self::DataDir(_) => Exit::Config,
            Self::Io(_) => Exit::Io,
            Self::StdoutClosed => output::stdout_closed(Exit::Success),
            Self::Internal(_) => Exit::Internal,
        }
    }

    /// The `kind` of this error in the Tonk error envelope.
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Unavailable { .. } | Self::NoAnswer { .. } | Self::NoneAvailable { .. } => {
                "unavailable"
            }
            Self::RuntimeDir(_) => RuntimeDirError::KIND,
            Self::Overlap { .. } | Self::DataDir(_) => DataDirError::KIND,
            Self::Io(_) | Self::StdoutClosed => "io",
            Self::Internal(_) => "internal",
        }
    }

    /// This error, which also says that the data directory belongs to another
    /// daemon if no daemon was found in `runtime_dir` and another daemon holds
    /// the data lock of `data_dir`. `sapling status` never starts a daemon, so
    /// it tests the data lock only to say so.
    ///
    /// A daemon of `runtime_dir` that is on its way up holds both locks, and
    /// is not another daemon. So the data lock counts only while the instance
    /// lock is free. A lock that cannot be tested adds nothing.
    ///
    /// The data lock is tested first, and the instance lock only while the
    /// data lock is held. The shared test of the instance lock can make a
    /// daemon of `runtime_dir` that starts at that moment exit `75`, as PDD001,
    /// "Stopping" notes, so with a free data lock `status` does not take it.
    /// The order also keeps a daemon of `runtime_dir` that starts between the
    /// two tests from being named: a daemon takes the instance lock before the
    /// data lock, so a daemon on its way up that holds the data lock at the
    /// first test still holds the instance lock at the second.
    ///
    /// The order does not cover a daemon of `runtime_dir` that stops between
    /// the two tests. A graceful stop releases the data lock and then the
    /// instance lock, so a daemon that holds the data lock at the first test
    /// can have released both by the second. For that moment, `status` names
    /// the stopping daemon as another daemon, with no process id, because its
    /// data lock has no holder by the time the message is made. The next
    /// `status` finds both locks free.
    ///
    /// The tests answer with a [`DataLockState`] and an
    /// [`InstanceLockState`], so they cannot be passed in the wrong order.
    pub fn with_data_dir(self, runtime_dir: &RuntimeDir, data_dir: &DataDir) -> Self {
        self.with_data_lock(
            || match auto_start::data_lock_is_held(data_dir) {
                Ok(true) => DataLockState::Held,
                Ok(false) | Err(_) => DataLockState::Free,
            },
            || match auto_start::lock_is_free(runtime_dir) {
                Ok(true) => InstanceLockState::Free,
                Ok(false) | Err(_) => InstanceLockState::Held,
            },
            || auto_start::data_dir_taken(data_dir),
        )
    }

    /// [`ClientError::with_data_dir`], with the tests of the locks given as
    /// functions: `data_lock` first, then `instance_lock` only if the data
    /// lock is held, and `taken` for the message.
    fn with_data_lock(
        self,
        data_lock: impl FnOnce() -> DataLockState,
        instance_lock: impl FnOnce() -> InstanceLockState,
        taken: impl FnOnce() -> Taken,
    ) -> Self {
        match self {
            Self::Unavailable {
                runtime_dir,
                socket,
                cause,
                taken: None,
            } if data_lock() == DataLockState::Held
                && instance_lock() == InstanceLockState::Free =>
            {
                Self::Unavailable {
                    runtime_dir,
                    socket,
                    cause,
                    taken: Some(Box::new(taken())),
                }
            }
            error => error,
        }
    }
}

/// The data lock of the data directory, as `sapling status` finds it. A lock
/// that cannot be tested counts as free, so it adds nothing to the message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DataLockState {
    Held,
    Free,
}

/// The instance lock of the runtime directory, as `sapling status` finds it.
/// A lock that cannot be tested counts as held, so it adds nothing to the
/// message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum InstanceLockState {
    Held,
    Free,
}

impl From<WriteError> for ClientError {
    fn from(error: WriteError) -> Self {
        match error {
            WriteError::Closed => Self::StdoutClosed,
            WriteError::Failed(_) => Self::Io(error.to_string()),
        }
    }
}

impl fmt::Display for ClientError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unavailable {
                runtime_dir,
                socket,
                cause,
                taken,
            } => {
                match cause {
                    None => write!(
                        f,
                        "no daemon running (runtime dir {})",
                        runtime_dir.display()
                    )?,
                    Some(cause) => {
                        write!(f, "no daemon available at {}: {cause}", socket.display())?;
                    }
                }
                match taken {
                    Some(taken) => write!(f, "; {taken}"),
                    None => Ok(()),
                }
            }
            Self::NoAnswer { socket, waited } => write!(
                f,
                "no daemon available at {}: the daemon did not answer in {} seconds",
                socket.display(),
                waited.as_secs_f64()
            ),
            Self::NoneAvailable {
                runtime_dir,
                waited,
                cause: None,
                lock,
                ..
            } => write!(
                f,
                "no daemon became available in {} seconds (runtime dir {}); {lock}",
                waited.as_secs_f64(),
                runtime_dir.display()
            ),
            Self::NoneAvailable {
                socket,
                waited,
                cause: Some(cause),
                lock,
                ..
            } => write!(
                f,
                "no daemon became available at {} in {} seconds: {cause}; {lock}",
                socket.display(),
                waited.as_secs_f64()
            ),
            Self::Overlap { runtime_dir, taken } => write!(
                f,
                "{taken}, and no daemon runs in the runtime dir {} of this client; \
                 set XDG_RUNTIME_DIR or SAPLING_RUNTIME_DIR to reach the other daemon",
                runtime_dir.display()
            ),
            Self::StdoutClosed => WriteError::Closed.fmt(f),
            Self::RuntimeDir(message)
            | Self::DataDir(message)
            | Self::Io(message)
            | Self::Internal(message) => f.write_str(message),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use serde_json::{Value, json};

    use super::*;
    use crate::envelope;
    use crate::instance_lock::InstanceLock;

    fn reply(status: u16, body: &str) -> Reply {
        Reply {
            status: StatusCode::from_u16(status).unwrap(),
            body: body.as_bytes().to_vec(),
        }
    }

    #[test]
    fn it_maps_each_status_class_to_its_exit_code() {
        let table = [
            (200, Exit::Success),
            (204, Exit::Success),
            (400, Exit::Refused),
            (404, Exit::Refused),
            (500, Exit::Internal),
            (503, Exit::Internal),
            (302, Exit::Internal),
        ];

        for (status, exit) in table {
            assert_eq!(reply(status, "").exit(), exit, "{status}");
        }
    }

    #[test]
    fn it_takes_the_message_of_a_failed_answer_from_its_envelope() {
        let reply = reply(
            404,
            r#"{"error":{"kind":"not_found","message":"no route for GET /x"}}"#,
        );

        assert_eq!(
            reply.message(),
            "the daemon answered 404 Not Found: not_found: no route for GET /x"
        );
    }

    #[test]
    fn it_falls_back_to_the_text_of_a_failed_answer_without_an_envelope() {
        assert_eq!(
            reply(500, " it broke \n").message(),
            "the daemon answered 500 Internal Server Error: it broke"
        );
        assert_eq!(
            reply(400, "").message(),
            "the daemon answered 400 Bad Request"
        );
    }

    #[test]
    fn it_gives_each_error_its_kind_and_exit_code() {
        let unavailable = ClientError::Unavailable {
            runtime_dir: PathBuf::from("/run/user/1000/sapling"),
            socket: PathBuf::from("/run/user/1000/sapling/sapling.sock"),
            cause: None,
            taken: None,
        };
        let no_answer = ClientError::NoAnswer {
            socket: PathBuf::from("/run/user/1000/sapling/sapling.sock"),
            waited: Duration::from_secs(10),
        };
        let none_available = ClientError::NoneAvailable {
            runtime_dir: PathBuf::from("/run/user/1000/sapling"),
            socket: PathBuf::from("/run/user/1000/sapling/sapling.sock"),
            waited: Duration::from_secs(5),
            cause: None,
            lock: LockSeen::Free { starts: 25 },
        };
        let taken = Box::new(Taken {
            dir: PathBuf::from("/home/ana/.local/share/sapling"),
            holder: None,
        });
        let data_held = ClientError::Unavailable {
            runtime_dir: PathBuf::from("/tmp/sapling-1000"),
            socket: PathBuf::from("/tmp/sapling-1000/sapling.sock"),
            cause: None,
            taken: Some(taken.clone()),
        };
        let overlap = ClientError::Overlap {
            runtime_dir: PathBuf::from("/tmp/sapling-1000"),
            taken,
        };
        let table = [
            (unavailable, "unavailable", Exit::Unavailable),
            (no_answer, "unavailable", Exit::Unavailable),
            (none_available, "unavailable", Exit::Unavailable),
            (data_held, "unavailable", Exit::Unavailable),
            (overlap, "data_dir", Exit::Config),
            (
                ClientError::RuntimeDir("x".into()),
                "runtime_dir",
                Exit::Config,
            ),
            (ClientError::DataDir("x".into()), "data_dir", Exit::Config),
            (ClientError::Io("x".into()), "io", Exit::Io),
            (ClientError::StdoutClosed, "io", Exit::Success),
            (
                ClientError::Internal("x".into()),
                "internal",
                Exit::Internal,
            ),
        ];

        for (error, kind, exit) in table {
            assert_eq!(error.kind(), kind, "{error:?}");
            assert_eq!(error.exit(), exit, "{error:?}");
        }
    }

    #[test]
    fn it_says_that_no_daemon_runs_when_nothing_listens() {
        let dir = std::env::temp_dir().join(format!("sapling-client-{}", std::process::id()));
        let client = Client::new(&RuntimeDir::at(&dir)).unwrap();

        let error = client.get("/api/sapling/status").unwrap_err();

        assert_eq!(error.kind(), "unavailable");
        assert_eq!(
            error.to_string(),
            format!("no daemon running (runtime dir {})", dir.display())
        );
        assert!(!dir.exists(), "the client should create nothing");
        let envelope: Value =
            serde_json::from_str(&envelope::error(error.kind(), &error.to_string())).unwrap();
        assert_eq!(envelope["error"]["kind"], json!("unavailable"));
    }

    /// A daemon that closes the connection in the middle of the body, with no
    /// answer, fails the request. The client does not wait for an answer that
    /// cannot come.
    #[test]
    fn it_fails_a_request_whose_connection_closes_mid_body_with_no_answer() {
        let (_temp, runtime_dir) = runtime_dir();
        let listener = std::os::unix::net::UnixListener::bind(runtime_dir.socket_path()).unwrap();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut some = vec![0; 1024 * 1024];
            stream.read_exact(&mut some).unwrap();
        });
        let client = Client::new(&runtime_dir).unwrap();
        let input = io::repeat(b'a').take(64 * 1024 * 1024);
        let started = Instant::now();

        let error = client
            .post_stream("/api/sapling/echo", "text/plain", input, &mut io::sink())
            .unwrap_err();

        server.join().unwrap();
        assert!(started.elapsed() < Duration::from_secs(5));
        assert_eq!(error.kind(), "internal", "{error}");
        assert!(
            error
                .to_string()
                .starts_with("the request to the daemon failed: "),
            "{error}"
        );
    }

    /// A daemon can answer before it reads the whole body, such as with a
    /// `503` in the middle of an upload, and close the connection. The client
    /// then fails to send the rest of its body, but still reads the answer.
    #[test]
    fn it_reads_an_answer_that_comes_before_the_whole_body_is_sent() {
        let answer = r#"{"error":{"kind":"internal","message":"shutting down"}}"#;
        for _ in 0..8 {
            let (_temp, runtime_dir) = runtime_dir();
            let listener =
                std::os::unix::net::UnixListener::bind(runtime_dir.socket_path()).unwrap();
            let server = std::thread::spawn(move || {
                let (mut stream, _) = listener.accept().unwrap();
                let mut some = vec![0; 1024 * 1024];
                stream.read_exact(&mut some).unwrap();
                let head = format!(
                    "HTTP/1.1 503 Service Unavailable\r\nContent-Type: application/json\r\n\
                     Connection: close\r\nContent-Length: {}\r\n\r\n{answer}",
                    answer.len()
                );
                stream.write_all(head.as_bytes()).unwrap();
            });
            let client = Client::new(&runtime_dir).unwrap();
            // Far more than the buffers of the socket hold, so the client is
            // still sending its body when the server closes the connection.
            let input = io::repeat(b'a').take(16 * 1024 * 1024);

            let streamed = client
                .post_stream("/api/sapling/echo", "text/plain", input, &mut io::sink())
                .unwrap();

            server.join().unwrap();
            let Streamed::Refused(reply) = streamed else {
                panic!("the answer is a refusal");
            };
            assert_eq!(reply.status, StatusCode::SERVICE_UNAVAILABLE);
            assert_eq!(reply.body, answer.as_bytes());
        }
    }

    #[test]
    fn it_says_that_no_daemon_is_available_when_the_daemon_does_not_answer() {
        let temp = tempfile::Builder::new()
            .prefix("sapling-client-")
            .tempdir()
            .unwrap();
        let runtime_dir = RuntimeDir::at(temp.path());
        // The kernel accepts a connection to a socket that listens, as it does
        // for a daemon that is stopped, but nothing reads the request.
        let _listener = std::os::unix::net::UnixListener::bind(runtime_dir.socket_path()).unwrap();
        let client =
            Client::with_answer_wait(&runtime_dir, std::time::Duration::from_millis(200)).unwrap();
        let started = std::time::Instant::now();

        let error = client.get("/api/sapling/status").unwrap_err();

        assert!(started.elapsed() < std::time::Duration::from_secs(5));
        assert_eq!(error.kind(), "unavailable");
        assert_eq!(
            error.to_string(),
            format!(
                "no daemon available at {}: the daemon did not answer in 0.2 seconds",
                runtime_dir.socket_path().display()
            )
        );
    }

    /// A start that counts how often the client calls it, and starts nothing.
    fn counted_start() -> (Arc<AtomicUsize>, impl Fn() -> io::Result<()> + 'static) {
        let starts = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&starts);
        (starts, move || {
            counter.fetch_add(1, Ordering::SeqCst);
            Ok(())
        })
    }

    /// A private runtime directory for one test.
    fn runtime_dir() -> (tempfile::TempDir, RuntimeDir) {
        let temp = tempfile::Builder::new()
            .prefix("sapling-client-")
            .tempdir()
            .unwrap();
        // `tempfile` leaves the mode to the umask.
        std::fs::set_permissions(
            temp.path(),
            std::os::unix::fs::PermissionsExt::from_mode(0o700),
        )
        .unwrap();
        let dir = RuntimeDir::at(temp.path());
        (temp, dir)
    }

    /// The data directory `data` in `runtime_dir`, as rule 2 of PDD002 gives
    /// it. It does not exist until a test creates it.
    fn data_dir(runtime_dir: &RuntimeDir) -> DataDir {
        DataDir::at(&runtime_dir.path().join("data"))
    }

    /// A daemon of another runtime directory that owns the data directory of
    /// `runtime_dir`: this process holds the data lock, and the lock file
    /// names it and that runtime directory, as a daemon writes it.
    struct OtherDaemon {
        runtime_dir: RuntimeDir,
        data_lock: Option<std::fs::File>,
        _temp: tempfile::TempDir,
    }

    impl OtherDaemon {
        fn new(runtime_dir: &RuntimeDir) -> Self {
            let (temp, other) = self::runtime_dir();
            let data_dir = data_dir(runtime_dir);
            std::fs::create_dir(data_dir.path()).unwrap();
            std::fs::set_permissions(
                data_dir.path(),
                std::os::unix::fs::PermissionsExt::from_mode(0o700),
            )
            .unwrap();
            let mut data_lock = std::fs::File::create(data_dir.lock_path()).unwrap();
            data_lock.try_lock().unwrap();
            write!(
                data_lock,
                "{}\n{}\n",
                std::process::id(),
                other.path().display()
            )
            .unwrap();
            Self {
                runtime_dir: other,
                data_lock: Some(data_lock),
                _temp: temp,
            }
        }
    }

    #[test]
    fn it_exits_78_when_the_data_lock_stays_held_while_the_instance_lock_is_free() {
        let (_temp, runtime_dir) = runtime_dir();
        let other = OtherDaemon::new(&runtime_dir);
        let (starts, start) = counted_start();
        let client = Client::new(&runtime_dir).unwrap().auto_start_with(
            &data_dir(&runtime_dir),
            Duration::from_secs(10),
            start,
        );
        let started = Instant::now();

        let error = client.get("/api/sapling/status").unwrap_err();

        let elapsed = started.elapsed();
        assert!(elapsed >= data_lock::RETRY, "{elapsed:?}");
        assert!(elapsed < Duration::from_secs(2), "{elapsed:?}");
        assert_eq!(starts.load(Ordering::SeqCst), 0);
        assert!(matches!(error, ClientError::Overlap { .. }), "{error:?}");
        assert_eq!(error.kind(), "data_dir");
        assert_eq!(error.exit(), Exit::Config);
        #[cfg(target_os = "linux")]
        assert_eq!(
            error.to_string(),
            format!(
                "the data directory {} belongs to another daemon (pid {}, runtime dir {}), \
                 and no daemon runs in the runtime dir {} of this client; \
                 set XDG_RUNTIME_DIR or SAPLING_RUNTIME_DIR to reach the other daemon",
                data_dir(&runtime_dir).path().display(),
                std::process::id(),
                other.runtime_dir.path().display(),
                runtime_dir.path().display()
            )
        );
    }

    #[test]
    fn it_names_the_held_data_lock_when_the_deadline_comes_first() {
        let (_temp, runtime_dir) = runtime_dir();
        let _other = OtherDaemon::new(&runtime_dir);
        let (starts, start) = counted_start();
        let client = Client::new(&runtime_dir).unwrap().auto_start_with(
            &data_dir(&runtime_dir),
            Duration::from_millis(200),
            start,
        );

        let error = client.get("/api/sapling/status").unwrap_err();

        assert_eq!(starts.load(Ordering::SeqCst), 0);
        assert!(
            matches!(
                error,
                ClientError::NoneAvailable {
                    lock: LockSeen::DataHeld(_),
                    ..
                }
            ),
            "{error:?}"
        );
        assert_eq!(error.exit(), Exit::Unavailable);
        let message = error.to_string();
        let expected = format!(
            "; the instance lock is free, but the data directory {} belongs to another daemon",
            data_dir(&runtime_dir).path().display()
        );
        assert!(message.contains(&expected), "{message}");
    }

    #[test]
    fn it_does_not_count_a_held_data_lock_while_the_instance_lock_is_held() {
        let (_temp, runtime_dir) = runtime_dir();
        let _other = OtherDaemon::new(&runtime_dir);
        let _held = InstanceLock::acquire(&runtime_dir).unwrap();
        let (starts, start) = counted_start();
        let client = Client::new(&runtime_dir).unwrap().auto_start_with(
            &data_dir(&runtime_dir),
            data_lock::RETRY + Duration::from_millis(300),
            start,
        );

        let error = client.get("/api/sapling/status").unwrap_err();

        assert_eq!(starts.load(Ordering::SeqCst), 0);
        assert!(
            matches!(
                error,
                ClientError::NoneAvailable {
                    lock: LockSeen::Held { .. },
                    ..
                }
            ),
            "{error:?}"
        );
    }

    /// A daemon that crashed can hold the data lock for a short time after
    /// its instance lock is free. The client waits, and then starts a daemon.
    #[test]
    fn it_starts_a_daemon_once_a_held_data_lock_is_released() {
        let (_temp, runtime_dir) = runtime_dir();
        let mut other = OtherDaemon::new(&runtime_dir);
        let data_lock = other.data_lock.take();
        let release = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            drop(data_lock);
        });
        let (starts, start) = counted_start();
        let client = Client::new(&runtime_dir).unwrap().auto_start_with(
            &data_dir(&runtime_dir),
            data_lock::RETRY + Duration::from_millis(300),
            start,
        );

        let error = client.get("/api/sapling/status").unwrap_err();

        release.join().unwrap();
        assert!(starts.load(Ordering::SeqCst) > 0);
        assert!(
            matches!(
                error,
                ClientError::NoneAvailable {
                    lock: LockSeen::Free { .. },
                    ..
                }
            ),
            "{error:?}"
        );
    }

    #[test]
    fn it_fails_with_exit_78_when_the_data_directory_turns_unsafe() {
        let (_temp, runtime_dir) = runtime_dir();
        let data_dir = data_dir(&runtime_dir);
        std::fs::create_dir(data_dir.path()).unwrap();
        std::fs::set_permissions(
            data_dir.path(),
            std::os::unix::fs::PermissionsExt::from_mode(0o755),
        )
        .unwrap();
        let (starts, start) = counted_start();
        let client = Client::new(&runtime_dir).unwrap().auto_start_with(
            &data_dir,
            Duration::from_secs(5),
            start,
        );

        let error = client.get("/api/sapling/status").unwrap_err();

        assert_eq!(starts.load(Ordering::SeqCst), 0);
        assert_eq!(error.kind(), "data_dir", "{error}");
        assert_eq!(error.exit(), Exit::Config);
    }

    /// A data directory whose lock file this user cannot open. The mode means
    /// nothing to root, so the caller skips the test then.
    fn unreadable_data_lock(runtime_dir: &RuntimeDir) -> Option<DataDir> {
        if rustix::process::geteuid().is_root() {
            return None;
        }
        let data_dir = data_dir(runtime_dir);
        std::fs::create_dir(data_dir.path()).unwrap();
        std::fs::set_permissions(
            data_dir.path(),
            std::os::unix::fs::PermissionsExt::from_mode(0o700),
        )
        .unwrap();
        std::fs::File::create(data_dir.lock_path()).unwrap();
        std::fs::set_permissions(
            data_dir.lock_path(),
            std::os::unix::fs::PermissionsExt::from_mode(0o000),
        )
        .unwrap();
        Some(data_dir)
    }

    #[test]
    fn it_fails_with_exit_4_when_the_data_lock_cannot_be_tested() {
        let (_temp, runtime_dir) = runtime_dir();
        let Some(data_dir) = unreadable_data_lock(&runtime_dir) else {
            return;
        };
        let (starts, start) = counted_start();
        let client = Client::new(&runtime_dir).unwrap().auto_start_with(
            &data_dir,
            Duration::from_secs(5),
            start,
        );

        let error = client.get("/api/sapling/status").unwrap_err();

        assert_eq!(starts.load(Ordering::SeqCst), 0);
        assert_eq!(error.kind(), "io", "{error}");
        assert_eq!(error.exit(), Exit::Io);
        let message = error.to_string();
        assert!(
            message.starts_with("cannot test the data lock: "),
            "{message}"
        );
        assert!(
            message.contains(&data_dir.lock_path().display().to_string()),
            "{message}"
        );
    }

    /// A pass of the connect loop that finds `found` `millis` after `start`.
    fn pass(held_since: &mut HeldSince, start: Instant, millis: u64, found: Found) -> bool {
        held_since.pass(found, start + Duration::from_millis(millis))
    }

    #[test]
    fn it_finds_an_overlap_once_the_data_lock_is_held_for_the_retry() {
        let mut held_since = HeldSince::default();
        let start = Instant::now();

        assert!(!pass(&mut held_since, start, 0, Found::DataHeld));
        assert!(!pass(&mut held_since, start, 999, Found::DataHeld));
        assert!(pass(&mut held_since, start, 1000, Found::DataHeld));
    }

    /// A data lock that is held, then free, then held again: a daemon that
    /// crashed released it, and a new one took it. The count starts again.
    #[test]
    fn it_counts_again_after_a_pass_that_finds_the_data_lock_free() {
        let mut held_since = HeldSince::default();
        let start = Instant::now();

        assert!(!pass(&mut held_since, start, 0, Found::DataHeld));
        assert!(!pass(&mut held_since, start, 900, Found::DataHeld));
        assert!(!pass(&mut held_since, start, 950, Found::Free));
        assert!(!pass(&mut held_since, start, 1100, Found::DataHeld));
        assert!(!pass(&mut held_since, start, 2099, Found::DataHeld));
        assert!(pass(&mut held_since, start, 2100, Found::DataHeld));
    }

    /// An instance lock that is held, then free again: a daemon of this
    /// runtime directory held both locks for a while. The count starts again.
    #[test]
    fn it_counts_again_after_a_pass_that_finds_the_instance_lock_held() {
        let mut held_since = HeldSince::default();
        let start = Instant::now();

        assert!(!pass(&mut held_since, start, 0, Found::DataHeld));
        assert!(!pass(&mut held_since, start, 900, Found::InstanceHeld));
        assert!(!pass(&mut held_since, start, 1000, Found::DataHeld));
        assert!(!pass(&mut held_since, start, 1999, Found::DataHeld));
        assert!(pass(&mut held_since, start, 2000, Found::DataHeld));
    }

    /// The error of `sapling status` with no daemon in `runtime_dir`.
    fn no_daemon(runtime_dir: &RuntimeDir) -> ClientError {
        Client::new(runtime_dir)
            .unwrap()
            .get("/api/sapling/status")
            .unwrap_err()
    }

    /// A test of the locks that records its name in `tests`, and gives
    /// `answer`.
    fn recorded<'a, T: 'a>(
        tests: &'a RefCell<Vec<&'static str>>,
        name: &'static str,
        answer: T,
    ) -> impl FnOnce() -> T + 'a {
        move || {
            tests.borrow_mut().push(name);
            answer
        }
    }

    fn some_taken() -> Taken {
        Taken {
            dir: PathBuf::from("/home/ana/.local/share/sapling"),
            holder: None,
        }
    }

    /// The shared test of the instance lock can make a daemon that starts at
    /// that moment exit `75`. With a free data lock, `status` has no reason
    /// to take it.
    #[test]
    fn it_does_not_test_the_instance_lock_while_the_data_lock_is_free() {
        let (_temp, runtime_dir) = runtime_dir();
        let tests = RefCell::new(Vec::new());

        let error = no_daemon(&runtime_dir).with_data_lock(
            recorded(&tests, "data", DataLockState::Free),
            recorded(&tests, "instance", InstanceLockState::Free),
            some_taken,
        );

        assert_eq!(*tests.borrow(), ["data"]);
        assert!(
            matches!(error, ClientError::Unavailable { taken: None, .. }),
            "{error:?}"
        );
    }

    #[test]
    fn it_tests_the_instance_lock_after_the_data_lock_is_found_held() {
        let (_temp, runtime_dir) = runtime_dir();
        for (instance, named) in [
            (InstanceLockState::Free, true),
            (InstanceLockState::Held, false),
        ] {
            let tests = RefCell::new(Vec::new());

            let error = no_daemon(&runtime_dir).with_data_lock(
                recorded(&tests, "data", DataLockState::Held),
                recorded(&tests, "instance", instance),
                some_taken,
            );

            assert_eq!(*tests.borrow(), ["data", "instance"]);
            let ClientError::Unavailable { taken, .. } = &error else {
                panic!("{error:?}");
            };
            assert_eq!(taken.is_some(), named, "{error:?}");
        }
    }

    /// A lock that cannot be tested adds nothing to the message of `status`.
    #[test]
    fn it_adds_nothing_to_status_when_the_data_lock_cannot_be_tested() {
        let (_temp, runtime_dir) = runtime_dir();
        let Some(data_dir) = unreadable_data_lock(&runtime_dir) else {
            return;
        };

        let error = no_daemon(&runtime_dir).with_data_dir(&runtime_dir, &data_dir);

        assert!(
            matches!(error, ClientError::Unavailable { taken: None, .. }),
            "{error:?}"
        );
        assert_eq!(error.exit(), Exit::Unavailable);
    }

    #[test]
    fn it_says_that_the_data_directory_belongs_to_another_daemon_with_no_daemon() {
        let (_temp, runtime_dir) = runtime_dir();
        let other = OtherDaemon::new(&runtime_dir);
        let error = Client::new(&runtime_dir)
            .unwrap()
            .get("/api/sapling/status")
            .unwrap_err();

        let error = error.with_data_dir(&runtime_dir, &data_dir(&runtime_dir));

        assert_eq!(error.kind(), "unavailable");
        assert_eq!(error.exit(), Exit::Unavailable);
        #[cfg(target_os = "linux")]
        assert_eq!(
            error.to_string(),
            format!(
                "no daemon running (runtime dir {}); the data directory {} belongs to \
                 another daemon (pid {}, runtime dir {})",
                runtime_dir.path().display(),
                data_dir(&runtime_dir).path().display(),
                std::process::id(),
                other.runtime_dir.path().display()
            )
        );
    }

    #[test]
    fn it_does_not_say_that_the_data_directory_belongs_to_another_daemon_when_it_is_free() {
        let (_temp, runtime_dir) = runtime_dir();
        let error = Client::new(&runtime_dir)
            .unwrap()
            .get("/api/sapling/status")
            .unwrap_err();

        let error = error.with_data_dir(&runtime_dir, &data_dir(&runtime_dir));

        assert_eq!(
            error.to_string(),
            format!(
                "no daemon running (runtime dir {})",
                runtime_dir.path().display()
            )
        );
    }

    /// A daemon of the same runtime directory on its way up holds both locks.
    /// It is not another daemon.
    #[test]
    fn it_does_not_say_that_the_data_directory_belongs_to_another_daemon_while_the_instance_lock_is_held()
     {
        let (_temp, runtime_dir) = runtime_dir();
        let _other = OtherDaemon::new(&runtime_dir);
        let _held = InstanceLock::acquire(&runtime_dir).unwrap();
        let error = Client::new(&runtime_dir)
            .unwrap()
            .get("/api/sapling/status")
            .unwrap_err();

        let error = error.with_data_dir(&runtime_dir, &data_dir(&runtime_dir));

        assert!(
            matches!(error, ClientError::Unavailable { taken: None, .. }),
            "{error:?}"
        );
    }

    #[test]
    fn it_starts_a_daemon_while_the_lock_is_free_until_the_deadline() {
        let (_temp, runtime_dir) = runtime_dir();
        let (starts, start) = counted_start();
        let client = Client::new(&runtime_dir).unwrap().auto_start_with(
            &data_dir(&runtime_dir),
            Duration::from_millis(300),
            start,
        );
        let started = Instant::now();

        let error = client.get("/api/sapling/status").unwrap_err();

        assert!(started.elapsed() >= Duration::from_millis(300));
        assert!(started.elapsed() < Duration::from_secs(5));
        // Each failed connection found the lock free, and started a daemon.
        let starts = starts.load(Ordering::SeqCst);
        assert!(starts > 1, "{starts:?}");
        assert!(
            matches!(
                error,
                ClientError::NoneAvailable { lock: LockSeen::Free { starts: seen }, .. }
                    if seen == starts
            ),
            "{error:?}"
        );
        assert_eq!(error.kind(), "unavailable");
        assert_eq!(error.exit(), Exit::Unavailable);
        assert_eq!(
            error.to_string(),
            format!(
                "no daemon became available in 0.3 seconds (runtime dir {}); \
                 the instance lock stayed free after {starts} daemon starts; \
                 run `sapling daemon start` to see why it does not start",
                runtime_dir.path().display()
            )
        );
    }

    #[test]
    fn it_starts_no_daemon_while_the_lock_is_held() {
        let (_temp, runtime_dir) = runtime_dir();
        let _held = InstanceLock::acquire(&runtime_dir).unwrap();
        let (starts, start) = counted_start();
        let client = Client::new(&runtime_dir).unwrap().auto_start_with(
            &data_dir(&runtime_dir),
            Duration::from_millis(200),
            start,
        );

        let error = client.get("/api/sapling/status").unwrap_err();

        assert_eq!(starts.load(Ordering::SeqCst), 0);
        assert!(
            matches!(error, ClientError::NoneAvailable { .. }),
            "{error:?}"
        );
        #[cfg(target_os = "linux")]
        assert_eq!(
            error.to_string(),
            format!(
                "no daemon became available in 0.2 seconds (runtime dir {}); \
                 the instance lock is held by pid {}",
                runtime_dir.path().display(),
                std::process::id()
            )
        );
    }

    #[test]
    fn it_starts_no_daemon_without_auto_start() {
        let (_temp, runtime_dir) = runtime_dir();
        let client = Client::new(&runtime_dir).unwrap();
        let started = Instant::now();

        let error = client.get("/api/sapling/status").unwrap_err();

        assert!(started.elapsed() < Duration::from_secs(1));
        assert!(
            matches!(error, ClientError::Unavailable { .. }),
            "{error:?}"
        );
        assert!(!runtime_dir.lock_path().exists());
    }

    #[test]
    fn it_starts_no_daemon_when_the_daemon_does_not_answer() {
        let (_temp, runtime_dir) = runtime_dir();
        // A daemon that accepts and does not answer, with no lock file, so the
        // lock is free. Only a failed connection may start a daemon.
        let _listener = std::os::unix::net::UnixListener::bind(runtime_dir.socket_path()).unwrap();
        let (starts, start) = counted_start();
        let client = Client::with_answer_wait(&runtime_dir, Duration::from_millis(200))
            .unwrap()
            .auto_start_with(&data_dir(&runtime_dir), Duration::from_secs(5), start);
        let started = Instant::now();

        let error = client.get("/api/sapling/status").unwrap_err();

        assert!(started.elapsed() < Duration::from_secs(2));
        assert_eq!(starts.load(Ordering::SeqCst), 0);
        assert!(matches!(error, ClientError::NoAnswer { .. }), "{error:?}");
        assert_eq!(error.exit(), Exit::Unavailable);
    }

    #[test]
    fn it_fails_with_exit_70_when_no_daemon_can_start() {
        let (_temp, runtime_dir) = runtime_dir();
        let client = Client::new(&runtime_dir).unwrap().auto_start_with(
            &data_dir(&runtime_dir),
            Duration::from_secs(5),
            || Err(io::Error::other("no such program")),
        );

        let error = client.get("/api/sapling/status").unwrap_err();

        assert_eq!(error.kind(), "internal");
        assert_eq!(error.exit(), Exit::Internal);
        assert_eq!(error.to_string(), "cannot start a daemon: no such program");
    }

    #[test]
    fn it_fails_with_exit_78_when_the_runtime_directory_turns_unsafe() {
        let (temp, runtime_dir) = runtime_dir();
        std::fs::set_permissions(
            temp.path(),
            <std::fs::Permissions as std::os::unix::fs::PermissionsExt>::from_mode(0o755),
        )
        .unwrap();
        let (starts, start) = counted_start();
        let client = Client::new(&runtime_dir).unwrap().auto_start_with(
            &data_dir(&runtime_dir),
            Duration::from_secs(5),
            start,
        );

        let error = client.get("/api/sapling/status").unwrap_err();

        assert_eq!(starts.load(Ordering::SeqCst), 0);
        assert_eq!(error.kind(), "runtime_dir", "{error}");
        assert_eq!(error.exit(), Exit::Config);
    }

    #[test]
    fn it_keeps_the_input_for_a_new_body_until_a_body_reads_it() {
        let input = Input::new(&b"hello"[..]);

        // A request that fails to connect drops its body unread.
        drop(input.body().unwrap());
        let mut body = input.body().expect("the input is still whole");
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let frame = runtime
            .block_on(std::future::poll_fn(|cx| {
                http_body::Body::poll_frame(Pin::new(&mut body), cx)
            }))
            .unwrap()
            .unwrap();

        assert_eq!(frame.into_data().unwrap(), Bytes::from_static(b"hello"));
        assert!(input.body().is_none(), "a body read the input");
    }

    /// A build id that no build of the client has.
    const OTHER_BUILD: &str = "0.0.0+0000000";

    fn build_header(build: &str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(BUILD_HEADER, build.parse().unwrap());
        headers
    }

    #[test]
    fn it_warns_when_the_daemon_is_another_build() {
        let warning = build_warning(&build_header("0.1.0+1a2b3c4"), "0.1.0+9f8e7d6");

        assert_eq!(
            warning.as_deref(),
            Some(
                "warning: daemon is build 0.1.0+1a2b3c4, this client is build 0.1.0+9f8e7d6.\n\
                 Restart the daemon to update it: sapling daemon stop"
            )
        );
    }

    #[test]
    fn it_does_not_warn_when_the_daemon_is_the_same_build() {
        assert_eq!(build_warning(&build_header(BUILD_ID), BUILD_ID), None);
    }

    #[test]
    fn it_does_not_warn_when_the_answer_names_no_build() {
        assert_eq!(build_warning(&HeaderMap::new(), BUILD_ID), None);
    }

    /// The standard error of a client under test, which the test reads back.
    #[derive(Clone, Default)]
    struct Warnings(Arc<Mutex<Vec<u8>>>);

    impl Warnings {
        fn text(&self) -> String {
            String::from_utf8(lock(&self.0).clone()).unwrap()
        }
    }

    impl Write for Warnings {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            lock(&self.0).extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    /// A standard error that fails every write, as `2>/dev/full` does.
    struct Full;

    impl Write for Full {
        fn write(&mut self, _: &[u8]) -> io::Result<usize> {
            Err(io::Error::from_raw_os_error(libc::ENOSPC))
        }

        fn flush(&mut self) -> io::Result<()> {
            Err(io::Error::from_raw_os_error(libc::ENOSPC))
        }
    }

    /// `client`, with its warnings sent to `warnings` in place of standard
    /// error.
    fn warning_to(mut client: Client, warnings: impl Write + 'static) -> Client {
        client.warnings = RefCell::new(Box::new(warnings));
        client
    }

    /// The warning that the client gives for a daemon of [`OTHER_BUILD`].
    fn other_build_warning() -> String {
        format!(
            "{}\n",
            build_warning(&build_header(OTHER_BUILD), BUILD_ID).unwrap()
        )
    }

    /// Answers `connections` connections on `listener`, each with `body` from
    /// a daemon of [`OTHER_BUILD`], and returns how many it answered.
    ///
    /// It reads the head of each request, and a chunked body up to its last
    /// chunk. The bodies of these tests hold no last chunk of their own.
    fn serve_other_build(
        listener: std::os::unix::net::UnixListener,
        connections: usize,
        body: &'static str,
    ) -> std::thread::JoinHandle<usize> {
        std::thread::spawn(move || {
            for answered in 0..connections {
                let Ok((mut stream, _)) = listener.accept() else {
                    return answered;
                };
                let mut request = Vec::new();
                let mut byte = [0; 1];
                let complete = |request: &[u8]| {
                    let text = String::from_utf8_lossy(request).to_ascii_lowercase();
                    match text.split_once("\r\n\r\n") {
                        Some((head, _)) if head.contains("transfer-encoding: chunked") => {
                            text.ends_with("\r\n0\r\n\r\n")
                        }
                        Some(_) => true,
                        None => false,
                    }
                };
                while !complete(&request) {
                    match stream.read(&mut byte) {
                        Ok(1) => request.push(byte[0]),
                        _ => break,
                    }
                }
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\
                     X-Sapling-Build: {OTHER_BUILD}\r\n\r\n{body}",
                    body.len()
                );
            }
            connections
        })
    }

    #[test]
    fn it_warns_once_across_the_requests_of_one_client() {
        let (_temp, runtime_dir) = runtime_dir();
        let listener = std::os::unix::net::UnixListener::bind(runtime_dir.socket_path()).unwrap();
        let server = serve_other_build(listener, 3, "hello");
        let warnings = Warnings::default();
        let client = warning_to(Client::new(&runtime_dir).unwrap(), warnings.clone());

        let first = client.get("/api/sapling/status").unwrap();
        let mut output = Vec::new();
        let streamed = client
            .post_stream(
                "/api/sapling/echo",
                "application/octet-stream",
                &b"hello"[..],
                &mut output,
            )
            .unwrap();
        let second = client.get("/api/sapling/status").unwrap();

        assert_eq!(server.join().unwrap(), 3);
        assert_eq!(
            (first.status, first.body.as_slice()),
            (StatusCode::OK, &b"hello"[..])
        );
        assert!(matches!(streamed, Streamed::Done), "{streamed:?}");
        assert_eq!(output, b"hello");
        assert_eq!(
            (second.status, second.body.as_slice()),
            (StatusCode::OK, &b"hello"[..])
        );
        assert_eq!(warnings.text(), other_build_warning());
    }

    #[test]
    fn it_warns_once_when_the_connect_loop_tries_again() {
        let (_temp, runtime_dir) = runtime_dir();
        let socket = runtime_dir.socket_path();
        let server = Arc::new(Mutex::new(None));
        let (starts, start) = {
            let server = Arc::clone(&server);
            let starts = Arc::new(AtomicUsize::new(0));
            let counter = Arc::clone(&starts);
            // The first start binds the socket, as a daemon would. The client
            // failed to connect once before it, and connects after it.
            (starts, move || {
                if counter.fetch_add(1, Ordering::SeqCst) == 0 {
                    let listener = std::os::unix::net::UnixListener::bind(&socket)?;
                    *lock(&server) = Some(serve_other_build(listener, 1, "hello"));
                }
                Ok(())
            })
        };
        let warnings = Warnings::default();
        let client = warning_to(
            Client::new(&runtime_dir).unwrap().auto_start_with(
                &data_dir(&runtime_dir),
                Duration::from_secs(5),
                start,
            ),
            warnings.clone(),
        );

        let mut output = Vec::new();
        let streamed = client
            .post_stream(
                "/api/sapling/echo",
                "application/octet-stream",
                &b"hello"[..],
                &mut output,
            )
            .unwrap();

        let server = lock(&server).take().expect("the client started a daemon");
        assert_eq!(server.join().unwrap(), 1);
        assert_eq!(starts.load(Ordering::SeqCst), 1);
        assert!(matches!(streamed, Streamed::Done), "{streamed:?}");
        assert_eq!(output, b"hello");
        assert_eq!(warnings.text(), other_build_warning());
    }

    /// A body that the client holds goes whole to the daemon that the connect
    /// loop started, after an attempt that could not connect.
    #[test]
    fn it_posts_the_whole_body_once_the_connect_loop_reaches_a_daemon() {
        let (_temp, runtime_dir) = runtime_dir();
        let socket = runtime_dir.socket_path();
        let server = Arc::new(Mutex::new(None));
        let start = {
            let server = Arc::clone(&server);
            move || {
                let listener = std::os::unix::net::UnixListener::bind(&socket)?;
                *lock(&server) = Some(std::thread::spawn(move || {
                    let (mut stream, _) = listener.accept().unwrap();
                    let mut request = Vec::new();
                    let mut byte = [0; 1];
                    while !request.ends_with(br#"{"name":"ana"}"#) {
                        stream.read_exact(&mut byte).unwrap();
                        request.push(byte[0]);
                    }
                    write!(
                        stream,
                        "HTTP/1.1 201 Created\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}"
                    )
                    .unwrap();
                    String::from_utf8(request).unwrap()
                }));
                Ok(())
            }
        };
        let client = Client::new(&runtime_dir).unwrap().auto_start_with(
            &data_dir(&runtime_dir),
            Duration::from_secs(5),
            start,
        );

        let reply = client
            .post(
                "/api/sapling/subject",
                "application/json",
                Bytes::from_static(br#"{"name":"ana"}"#),
            )
            .unwrap();

        let server = lock(&server).take().expect("the client started a daemon");
        let request = server.join().unwrap().to_ascii_lowercase();
        assert_eq!(reply.status, StatusCode::CREATED);
        assert_eq!(reply.body, b"{}");
        assert!(
            request.starts_with("post /api/sapling/subject http/1.1\r\n"),
            "{request}"
        );
        assert!(
            request.contains("\r\ncontent-type: application/json\r\n"),
            "{request}"
        );
        assert!(request.contains("\r\ncontent-length: 14\r\n"), "{request}");
    }

    #[test]
    fn it_completes_the_request_when_the_warning_cannot_be_written() {
        let (_temp, runtime_dir) = runtime_dir();
        let listener = std::os::unix::net::UnixListener::bind(runtime_dir.socket_path()).unwrap();
        let server = serve_other_build(listener, 2, "hello");
        let client = warning_to(Client::new(&runtime_dir).unwrap(), Full);

        let reply = client.get("/api/sapling/status").unwrap();
        let mut output = Vec::new();
        let streamed = client
            .post_stream(
                "/api/sapling/echo",
                "application/octet-stream",
                &b"hello"[..],
                &mut output,
            )
            .unwrap();

        assert_eq!(server.join().unwrap(), 2);
        assert_eq!(
            (reply.status, reply.body.as_slice()),
            (StatusCode::OK, &b"hello"[..])
        );
        assert_eq!(reply.exit(), Exit::Success);
        assert!(matches!(streamed, Streamed::Done), "{streamed:?}");
        assert_eq!(output, b"hello");
    }
}
