//! `/mcp`: the hosted agent's MCP endpoint, Streamable HTTP without SSE.
//!
//! A request carries an agent session token (`tonk-identity`'s
//! [`AgentSessionToken`]) as its Bearer: the `agent space -> session`
//! powerline and the session's seed, nothing else. The front decodes and
//! verifies it, and answers JSON-RPC over `POST`: `initialize`, `ping`,
//! `tools/list` and `tools/call`. A missing or bad token is answered
//! `401` with the protected resource metadata the OAuth client discovers
//! the authorization server from.
//!
//! `initialize` mints `Mcp-Session-Id`: a nonce and a MAC over it and the
//! token's hash, under a secret only the host holds. Every later request
//! must send an id that verifies for its own token, so a client can
//! neither pick an id nor reuse one under another token. The id names the
//! writer key (see [`super::writer_seed`]), so each MCP session writes as
//! its own DID.
//!
//! Spaces and access:
//!
//! - the agent space itself, through the powerline: read and write;
//! - each space the agent space holds a grant for: the approval retains
//!   each chain `space -> ... -> agent space` in the agent space, with a
//!   directory entry naming the space (see [`super::access`]). The front
//!   asks the agent space's own writer, which stays warm, to classify
//!   them: readable when a chain in force reaches `/use/get/...`,
//!   writable when one also reaches `/use/put/...`. `tonk_evaluate` is
//!   refused for a space without put grants, and the access service
//!   refuses a put such a chain carries anyway. The writer of a granted
//!   space pulls the same chains from the agent space to act with.
//!
//! What is not checked here: revocation. The access service checks every
//! chain an invocation carries against its revocation index, and every
//! read pulls and every write pulls and pushes through it, so a revoked
//! session or grant fails at its next sync. A read answered from the
//! writer's local state without a pull (a read while a write holds the
//! lock) is not re-checked.
//!
//! Nothing here knows where the writers live: [`Writers`] is a Durable
//! Object namespace in the Host Worker and a map of [`super::SpaceWriter`]s
//! in native tests.
//!
//! Each `tools/call` gets a trace id, sent to the writers it reaches and
//! answered in [`TRACE_HEADER`], and its steps' times are answered in
//! `Server-Timing`. The endpoint hands one [`ToolEvent`] per call to its
//! sink (see [`super::telemetry`]).

use axum::body::Body;
use axum::http::{HeaderValue, Method, Request, Response, StatusCode, header};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64;
use dialog_varsig::Did;
use http_body_util::BodyExt as _;
use serde_json::{Value, json};
use tonk_identity::agent::{AgentSessionToken, decode_agent_session_token};

use super::WriterSession;
pub use super::access::{AgentAccess, SpaceAccess};
use super::telemetry::{self, Outcome, Steps, ToolEvent};
pub use super::telemetry::{SERVER_TIMING, TRACE_HEADER};

#[path = "../../../../tonk-cli/src/output.rs"]
#[allow(dead_code)]
mod output;

#[path = "../../../../tonk-cli/src/guide.rs"]
#[allow(dead_code)]
mod guide;

/// The shared tool catalog every Tonk MCP host describes its tools from.
const CATALOG: &str = include_str!("../../../../../mcp/tools.json");

/// Tools this endpoint offers, in catalog order.
const TOOLS: &[&str] = &[
    "tonk_list_spaces",
    "tonk_query",
    "tonk_evaluate",
    "tonk_guide",
];

/// Tools that act on one space take its subject.
const SCOPED: &[&str] = &["tonk_query", "tonk_evaluate"];

/// The MCP revision answered when a client asks for one this endpoint
/// does not know.
const PROTOCOL_VERSION: &str = "2025-06-18";

/// MCP revisions this endpoint speaks. None of them needs SSE from a
/// server that answers every request with JSON.
const PROTOCOL_VERSIONS: &[&str] = &["2025-06-18", "2025-03-26", "2024-11-05"];

/// The `Mcp-Session-Id` header.
pub const MCP_SESSION_HEADER: &str = "mcp-session-id";

/// Context for the MAC key binding session ids to tokens.
const SESSION_MAC_CONTEXT: &str = "tonk 2026-10-29 hosted agent mcp session id v1";

/// Bytes of nonce and of MAC in a session id.
const NONCE_BYTES: usize = 16;
const MAC_BYTES: usize = 16;

/// The largest JSON-RPC request accepted, in bytes.
const MAX_REQUEST_BYTES: usize = 256 * 1024;

/// The agent space writer's route answering [`AgentAccess`] as JSON.
pub const ACCESS_ROUTE: &str = "/api/access";

/// Header on a request to a granted space's writer: the CIDs of the
/// grants the front found for the space, comma separated, so the writer
/// pulls the agent space again when one is new to it
/// ([`super::SpaceWriter::admit`]).
pub const GRANTS_HEADER: &str = "x-tonk-space-grants";

/// Header on a request to a granted space's writer: the `home.address`
/// its grant carries, when it carries one.
pub const ADDRESS_HEADER: &str = "x-tonk-space-address";

/// Where a writer mounts a space: `named`, the `home.address` the space's
/// grant carries in its signed meta, as the CLI and the web app sync a
/// space with its recorded home; `configured`, the access service the
/// host is configured with, when the grant names none or names an
/// address that is not usable (`https`, or `http` on a loopback host).
///
/// The address comes from the grant, not the agent space's directory:
/// the agent can write its directory, but not a delegation's signed meta.
pub fn mount_address(named: Option<&str>, configured: &str) -> String {
    let usable = |address: &str| {
        url::Url::parse(address).is_ok_and(|url| match url.scheme() {
            "https" => url.host().is_some(),
            "http" => matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]")),
            _ => false,
        })
    };
    match named {
        Some(named) if usable(named) => named.to_owned(),
        _ => configured.to_owned(),
    }
}

/// A token that decoded and verified: the agent space's powerline to the
/// session whose seed it carries. Which other spaces it reaches is the
/// agent space's to say ([`AgentAccess`]).
pub struct Verified {
    token: AgentSessionToken,
    hash: [u8; 32],
}

impl Verified {
    /// The decoded token.
    pub fn token(&self) -> &AgentSessionToken {
        &self.token
    }

    /// The agent space.
    pub fn agent(&self) -> &Did {
        self.token.agent()
    }

    /// What the writer of a space for the MCP session `mcp_session` acts
    /// with: the session's seed and powerline, and where the agent space
    /// syncs, to pull its grants from.
    pub fn writer_session(&self, mcp_session: &str) -> WriterSession {
        WriterSession {
            seed: self.token.seed().clone(),
            powerline: self.token.powerline().clone(),
            mcp_session: mcp_session.to_owned(),
            home: self.token.home().clone(),
        }
    }
}

/// Decode `bearer` and check it. Every refusal is a reason to answer
/// `401`.
///
/// [`decode_agent_session_token`] checks the token's own delegations:
/// the seed's DID is the outer delegation's issuer and audience, and the
/// powerline from the agent space is addressed to it and signed. Grants
/// the token may still carry from an older approval are ignored: access
/// to other spaces is read from the agent space.
pub async fn verify(bearer: &str) -> Result<Verified, String> {
    let token = decode_agent_session_token(bearer)
        .await
        .map_err(|error| error.to_string())?;
    Ok(Verified {
        hash: *blake3::hash(bearer.trim().as_bytes()).as_bytes(),
        token,
    })
}

/// Where the front sends a space's reads and writes.
#[allow(async_fn_in_trait)]
pub trait Writers {
    /// Serve `request` on the writer of `space` for `mcp_session`.
    ///
    /// `request` is one of the writer's routes relative to the space:
    /// `POST /api/query` (a read), `POST /api/evaluate` (a write), or
    /// `GET` [`ACCESS_ROUTE`] (to the agent space's writer). A request to
    /// another space carries [`GRANTS_HEADER`] and, when the directory
    /// names one, [`ADDRESS_HEADER`], the remote its writer mounts.
    /// `bearer` is the token as it arrived, for writers that decode it
    /// themselves.
    async fn call(
        &self,
        verified: &Verified,
        bearer: &str,
        mcp_session: &str,
        space: &Did,
        request: Request<Body>,
    ) -> Response<Body>;
}

/// The MAC key session ids are bound under, derived from the host's
/// secret.
#[derive(Clone)]
pub struct SessionKey([u8; 32]);

impl SessionKey {
    /// Derive the key from `secret`, any string with enough entropy.
    pub fn derive(secret: &str) -> Self {
        Self(blake3::derive_key(SESSION_MAC_CONTEXT, secret.as_bytes()))
    }

    /// Private object name for a verified guest connection and one chat.
    pub fn guest_chat(&self, bearer: &str, chat: &str) -> String {
        let mut hasher = blake3::Hasher::new_keyed(&self.0);
        hasher.update(b"guest chat v1\0");
        hasher.update(blake3::hash(bearer.as_bytes()).as_bytes());
        hasher.update(chat.as_bytes());
        hasher.finalize().to_hex().to_string()
    }

    fn mac(&self, token_hash: &[u8; 32], nonce: &[u8]) -> [u8; MAC_BYTES] {
        let mut hasher = blake3::Hasher::new_keyed(&self.0);
        hasher.update(token_hash);
        hasher.update(nonce);
        let mut mac = [0u8; MAC_BYTES];
        mac.copy_from_slice(&hasher.finalize().as_bytes()[..MAC_BYTES]);
        mac
    }

    /// A fresh session id for the token whose hash is `token_hash`.
    pub fn mint(&self, token_hash: &[u8; 32]) -> String {
        let nonce: [u8; NONCE_BYTES] = rand::random();
        let mut id = nonce.to_vec();
        id.extend_from_slice(&self.mac(token_hash, &nonce));
        B64.encode(id)
    }

    /// Whether `id` was minted by [`mint`](Self::mint) for this token.
    pub fn verify(&self, token_hash: &[u8; 32], id: &str) -> bool {
        let Ok(bytes) = B64.decode(id) else {
            return false;
        };
        if bytes.len() != NONCE_BYTES + MAC_BYTES {
            return false;
        }
        let (nonce, mac) = bytes.split_at(NONCE_BYTES);
        let expected = self.mac(token_hash, nonce);
        // Constant time, so a client cannot find a MAC byte by byte.
        mac.iter()
            .zip(expected)
            .fold(0u8, |diff, (a, b)| diff | (a ^ b))
            == 0
    }
}

/// The endpoint: what serves `/mcp` given its origin, a session key and
/// the writers.
pub struct McpEndpoint<'a, W> {
    /// The origin `/mcp` is served at, such as `https://tonk.foundation`.
    pub origin: &'a str,
    /// The key session ids are bound under.
    pub key: &'a SessionKey,
    /// Where tool calls on a space go.
    pub writers: &'a W,
    /// The key view tickets are bound under.
    pub tickets: &'a super::view::TicketKey,
    /// Where each tool call's [`ToolEvent`] goes: [`telemetry::log`] in
    /// the Host Worker.
    pub events: telemetry::Sink<'a>,
    /// Where MCP Events subscriptions live, when this host publishes
    /// events ([`super::events`]); without it the `events/*` methods are
    /// not offered.
    pub subscriptions: Option<&'a dyn super::events::Subscriptions>,
}

/// Why [`McpEndpoint::poll`] read nothing.
#[derive(Debug)]
pub enum PollError {
    /// The connection may no longer read the space, or its token no
    /// longer verifies: the subscription should stop.
    Refused(String),
    /// Anything else; the next poll may succeed.
    Failed(String),
}

/// What one tool call records as it runs.
struct Call {
    trace: String,
    /// When the request arrived ([`tonk_common::diagnostics::now_ms`]).
    began: f64,
    steps: Steps,
    /// Set where a call is refused, rejected or fails; otherwise read
    /// from the answer's `isError`.
    outcome: Option<(Outcome, String)>,
    space: Option<Did>,
}

impl Call {
    fn end(&mut self, outcome: Outcome, kind: &str) {
        self.outcome = Some((outcome, kind.to_owned()));
    }
}

/// How a writer's failed answer of `status` ends a call.
fn writer_outcome(status: StatusCode) -> Outcome {
    match status {
        StatusCode::BAD_REQUEST | StatusCode::UNPROCESSABLE_ENTITY => Outcome::Invalid,
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => Outcome::Refused,
        _ => Outcome::Error,
    }
}

/// A writer's error code as an event's reason: one in the writer's own
/// shape, such as `WRITE_NOT_LANDED`, lowercased; none for anything else.
fn writer_code(code: &str) -> Option<String> {
    let shaped = !code.is_empty()
        && code.len() <= 40
        && code
            .bytes()
            .all(|byte| byte.is_ascii_uppercase() || byte == b'_');
    shaped.then(|| code.to_ascii_lowercase())
}

/// The name a tool is recorded under: its own when it could be one this
/// endpoint serves, `other` otherwise, so a client cannot write arbitrary
/// text into the logs.
fn recorded_tool(name: &str) -> String {
    let plausible = !name.is_empty()
        && name.len() <= 40
        && name
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte == b'_');
    if plausible {
        name.to_owned()
    } else {
        "other".to_owned()
    }
}

impl<W: Writers> McpEndpoint<'_, W> {
    /// Answer one request to `/mcp`.
    pub async fn serve(&self, request: Request<Body>) -> Response<Body> {
        let began = tonk_common::diagnostics::now_ms();
        let mut steps = Steps::start();
        let bearer = request
            .headers()
            .get(header::AUTHORIZATION)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| {
                value
                    .strip_prefix("Bearer ")
                    .or_else(|| value.strip_prefix("bearer "))
            })
            .map(|value| value.trim().to_owned());
        let Some(bearer) = bearer.filter(|bearer| !bearer.is_empty()) else {
            return self.unauthorized("missing bearer token");
        };
        let verified = match verify(&bearer).await {
            Ok(verified) => verified,
            Err(error) => return self.unauthorized(&error),
        };
        steps.lap("verify");
        match *request.method() {
            Method::POST => {}
            // No server-initiated stream, and sessions end on their own.
            Method::GET | Method::DELETE => {
                return plain(StatusCode::METHOD_NOT_ALLOWED, "only POST is served");
            }
            _ => return plain(StatusCode::METHOD_NOT_ALLOWED, "only POST is served"),
        }
        let session = request
            .headers()
            .get(MCP_SESSION_HEADER)
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned);
        let body = match request.into_body().collect().await {
            Ok(body) => body.to_bytes(),
            Err(error) => return plain(StatusCode::BAD_REQUEST, &error.to_string()),
        };
        if body.len() > MAX_REQUEST_BYTES {
            return plain(StatusCode::PAYLOAD_TOO_LARGE, "request too large");
        }
        let message: Value = match serde_json::from_slice(&body) {
            Ok(message) => message,
            Err(error) => {
                return rpc(
                    StatusCode::BAD_REQUEST,
                    json!({
                        "jsonrpc": "2.0",
                        "id": null,
                        "error": { "code": -32700, "message": error.to_string() },
                    }),
                );
            }
        };
        if !message.is_object() {
            return rpc(
                StatusCode::BAD_REQUEST,
                json!({
                    "jsonrpc": "2.0",
                    "id": null,
                    "error": { "code": -32600, "message": "batches are not served" },
                }),
            );
        }
        let method = message["method"].as_str().unwrap_or_default().to_owned();
        let id = message.get("id").cloned();

        if method == "initialize" {
            let Some(id) = id else {
                return plain(StatusCode::BAD_REQUEST, "initialize needs an id");
            };
            let session = self.key.mint(&verified.hash);
            let asked = message["params"]["protocolVersion"]
                .as_str()
                .unwrap_or_default();
            let version = if PROTOCOL_VERSIONS.contains(&asked) {
                asked
            } else {
                PROTOCOL_VERSION
            };
            let mut capabilities = json!({
                "tools": { "listChanged": false },
                "resources": {},
                "extensions": { "io.modelcontextprotocol/ui": {} },
            });
            if self.subscriptions.is_some() {
                capabilities["events"] = json!({});
            }
            let mut response = rpc(
                StatusCode::OK,
                json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "protocolVersion": version,
                        "capabilities": capabilities,
                        "serverInfo": {
                            "name": "tonk",
                            "title": "Tonk",
                            "version": env!("CARGO_PKG_VERSION"),
                        },
                        "instructions": instructions(self.origin),
                    },
                }),
            );
            if let Ok(value) = HeaderValue::from_str(&session) {
                response.headers_mut().insert(MCP_SESSION_HEADER, value);
            }
            return response;
        }

        let Some(session) = session else {
            return plain(StatusCode::BAD_REQUEST, "missing Mcp-Session-Id");
        };
        if !self.key.verify(&verified.hash, &session) {
            // The spec's answer to a session the server does not hold:
            // the client starts a new one with `initialize`.
            return plain(StatusCode::NOT_FOUND, "unknown MCP session");
        }
        let Some(id) = id else {
            // A notification or a response: nothing to answer.
            return accepted();
        };
        let result = match method.as_str() {
            "ping" => Ok(json!({})),
            "tools/list" => {
                let mut tools = tools();
                tools.extend(super::view::tools());
                tools.extend(super::creation::tools());
                tools.extend(super::join::tools());
                tools.extend(super::propose::tools());
                Ok(json!({ "tools": tools }))
            }
            "resources/list" => {
                let mut resources = guide_resources();
                resources.extend(super::view::resources());
                resources.extend(super::join::resources());
                resources.extend(super::card::resources());
                Ok(json!({ "resources": resources }))
            }
            "resources/templates/list" => Ok(json!({ "resourceTemplates": [] })),
            "events/list" if self.subscriptions.is_some() => Ok(super::events::definitions()),
            "events/subscribe" | "events/unsubscribe" if self.subscriptions.is_some() => {
                self.subscription(
                    method == "events/subscribe",
                    &message["params"],
                    &verified,
                    &bearer,
                    &session,
                )
                .await
            }
            "resources/read" => {
                let uri = message["params"]["uri"].as_str().unwrap_or_default();
                read_guide(uri)
                    .or_else(|| super::view::read_resource(uri, self.origin))
                    .or_else(|| super::join::read_resource(uri, self.origin))
                    .or_else(|| super::card::read_resource(uri, self.origin))
                    .ok_or_else(
                        || json!({ "code": -32602, "message": format!("no resource {uri}") }),
                    )
            }
            "tools/call" => {
                let params = &message["params"];
                steps.lap("request");
                let mut call = Call {
                    trace: telemetry::trace(),
                    began,
                    steps,
                    outcome: None,
                    space: None,
                };
                let result = self
                    .call_tool(&verified, &bearer, &session, params, &mut call)
                    .await;
                let tool = recorded_tool(params["name"].as_str().unwrap_or_default());
                let answer = rpc(
                    StatusCode::OK,
                    json!({ "jsonrpc": "2.0", "id": id, "result": result }),
                );
                return self.record(answer, call, tool, &verified, &session, &result);
            }
            _ => Err(json!({ "code": -32601, "message": format!("no method {method}") })),
        };
        rpc(
            StatusCode::OK,
            match result {
                Ok(result) => json!({ "jsonrpc": "2.0", "id": id, "result": result }),
                Err(error) => json!({ "jsonrpc": "2.0", "id": id, "error": error }),
            },
        )
    }

    /// Send `call`'s event to the sink, and answer `answer` with its trace
    /// id and steps.
    fn record(
        &self,
        mut answer: Response<Body>,
        mut call: Call,
        tool: String,
        verified: &Verified,
        session: &str,
        result: &Value,
    ) -> Response<Body> {
        call.steps.lap("answer");
        let ms = tonk_common::diagnostics::now_ms() - call.began;
        let (outcome, kind) = match call.outcome {
            Some((outcome, kind)) => (outcome, Some(kind)),
            None if result["isError"] == json!(true) => (Outcome::Error, None),
            None => (Outcome::Ok, None),
        };
        let event = ToolEvent {
            event: "mcp.tool",
            trace: call.trace,
            tool,
            outcome,
            kind,
            ms: telemetry::round(ms),
            steps: telemetry::step_map(&call.steps),
            space: call.space.as_ref().map(telemetry::short_did),
            agent: telemetry::short_did(verified.agent()),
            session: telemetry::short(session),
        };
        let headers = answer.headers_mut();
        if let Ok(value) = HeaderValue::from_str(&event.trace) {
            headers.insert(TRACE_HEADER, value);
        }
        let mut timing = call.steps;
        timing.push("total", ms);
        timing.insert(headers);
        (self.events)(&event);
        answer
    }

    async fn call_tool(
        &self,
        verified: &Verified,
        bearer: &str,
        session: &str,
        params: &Value,
        call: &mut Call,
    ) -> Value {
        let name = params["name"].as_str().unwrap_or_default();
        let arguments = &params["arguments"];
        match name {
            "tonk_list_spaces" => match self.access(verified, bearer, session, call).await {
                Ok(access) => tool_result(json!({ "spaces": list_spaces(&access) }), false),
                Err(error) => tool_result(json!(error), true),
            },
            "tonk_guide" => {
                let topic = arguments["topic"].as_str().unwrap_or("");
                let body = if topic == "context" || topic == "agent" {
                    Some(HOSTED)
                } else {
                    guide::topic(topic)
                };
                match (topic, body) {
                    ("", _) => tool_result(
                        json!({
                            "topics": guide::TOPICS,
                            "usage": "Call tonk_guide with a topic.",
                        }),
                        false,
                    ),
                    (_, Some(body)) => tool_result(json!(body), false),
                    (_, None) => {
                        call.end(Outcome::Invalid, "unknown_topic");
                        tool_result(json!("Unknown guide topic."), true)
                    }
                }
            }
            "tonk_query" | "tonk_evaluate" => {
                let write = name == "tonk_evaluate";
                let Some(space) = arguments["space"].as_str() else {
                    call.end(Outcome::Invalid, "no_space");
                    return tool_result(
                        json!("`space` is required: an exact subject from tonk_list_spaces."),
                        true,
                    );
                };
                let Some(document) = arguments["document"]
                    .as_str()
                    .filter(|document| !document.is_empty())
                else {
                    call.end(Outcome::Invalid, "no_document");
                    return tool_result(json!("`document` is required."), true);
                };
                let Ok(space) = space.parse::<Did>() else {
                    call.end(Outcome::Invalid, "bad_space");
                    return tool_result(json!(format!("`{space}` is not a space DID.")), true);
                };
                call.space = Some(space.clone());
                if write {
                    let confirm = arguments["confirm"].as_bool().unwrap_or(false);
                    return self
                        .evaluate(verified, bearer, session, &space, document, confirm, call)
                        .await;
                }
                // The agent space is reached through the powerline alone;
                // any other space through what the agent space holds.
                let granted = if &space == verified.agent() {
                    None
                } else {
                    let access = match self.access(verified, bearer, session, call).await {
                        Ok(access) => access,
                        Err(error) => return tool_result(json!(error), true),
                    };
                    if let Some((kind, refusal)) = refusal(access.get(&space), &space, write) {
                        call.end(Outcome::Refused, kind);
                        return tool_result(json!(refusal), true);
                    }
                    access.get(&space).cloned()
                };
                let path = if write {
                    "/api/evaluate".to_owned()
                } else {
                    // A page of a large read: the writer caps reads and
                    // answers the next cursor.
                    let mut page = url::form_urlencoded::Serializer::new(String::new());
                    let limit = arguments["limit"].as_u64().unwrap_or(DEFAULT_LIMIT);
                    page.append_pair("limit", &limit.to_string());
                    if let Some(cursor) = arguments["cursor"].as_str() {
                        page.append_pair("cursor", cursor);
                    }
                    let page = page.finish();
                    if page.is_empty() {
                        "/api/query".to_owned()
                    } else {
                        format!("/api/query?{page}")
                    }
                };
                let mut request = Request::builder()
                    .method(Method::POST)
                    .uri(path)
                    .header(header::CONTENT_TYPE, "text/plain")
                    .header(TRACE_HEADER, &call.trace);
                if let Some(granted) = &granted {
                    request = request.header(GRANTS_HEADER, granted.grants.join(","));
                    if let Some(address) = &granted.address {
                        request = request.header(ADDRESS_HEADER, address);
                    }
                }
                let Ok(request) = request.body(Body::from(document.to_owned())) else {
                    call.end(Outcome::Error, "bad_directory_entry");
                    return tool_result(json!("The space's directory entry is malformed."), true);
                };
                call.steps.lap("prepare");
                let response = self
                    .writers
                    .call(verified, bearer, session, &space, request)
                    .await;
                call.steps.lap("writer");
                call.steps
                    .extend_within("writer", Steps::of(response.headers()));
                let status = response.status();
                let body = response
                    .into_body()
                    .collect()
                    .await
                    .map(|body| body.to_bytes())
                    .unwrap_or_default();
                let text = if status.is_success() {
                    notation(&body, write)
                } else {
                    None
                };
                let body = match serde_json::from_slice::<Value>(&body) {
                    Ok(value) => value,
                    Err(_) => json!(String::from_utf8_lossy(&body)),
                };
                if !status.is_success() {
                    let kind = body["code"]
                        .as_str()
                        .and_then(writer_code)
                        .unwrap_or_else(|| format!("http_{}", status.as_u16()));
                    call.end(writer_outcome(status), &kind);
                }
                let mut answer = tool_result(without_revisions(body), !status.is_success());
                // The model reads notation; programs read the JSON beside it.
                if let Some(text) = text {
                    answer["content"] = json!([{ "type": "text", "text": text }]);
                }
                answer
            }
            super::propose::SHARE => self.share_link(arguments, verified, bearer, call).await,
            super::propose::LEAVE => {
                self.leave_space(arguments, verified, bearer, session, call)
                    .await
            }
            super::propose::RENAME | super::propose::REMOVE_MEMBER => {
                self.key_command(name, arguments, verified, bearer, session, call)
                    .await
            }
            super::propose::APPLY | super::propose::DISMISS => {
                self.answer_proposal(name, arguments, verified, bearer, session, call)
                    .await
            }
            super::creation::CREATE | super::creation::CONFIRM => {
                super::creation::call(name, arguments, verified, self.writers, bearer).await
            }
            super::join::JOIN | super::join::ACCEPT => super::join::call(
                name,
                arguments,
                verified,
                self.writers,
                bearer,
                session,
                self.origin,
            )
            .await
            .unwrap_or_else(|| tool_result(json!("Tool unavailable."), true)),
            _ => match super::view::call(
                name,
                arguments,
                verified,
                self.writers,
                bearer,
                session,
                self.origin,
                self.tickets,
            )
            .await
            {
                Some(result) => result,
                None => tool_result(json!("Tool unavailable."), true),
            },
        }
    }

    /// `tonk_evaluate`: write `document` to `space`, or with `confirm`,
    /// propose it and write nothing (see [`super::propose`]). A document
    /// that names a [key command](super::propose::KEY_COMMANDS) is always
    /// proposed. The result
    /// carries the card the host draws: the receipt, the ask, or a tell.
    #[allow(clippy::too_many_arguments)]
    async fn evaluate(
        &self,
        verified: &Verified,
        bearer: &str,
        session: &str,
        space: &Did,
        document: &str,
        confirm: bool,
        call: &mut Call,
    ) -> Value {
        let reached = match self
            .reach(verified, bearer, session, space, true, call)
            .await
        {
            Ok(reached) => reached,
            Err(refused) => return refused,
        };
        // A key command is the person's to confirm, whatever the agent sent:
        // a document that names one is proposed at once, and the writer
        // refuses one it runs unproposed however it is spelled.
        let confirm = confirm || super::propose::names_key_command(document);
        let route = if confirm {
            super::propose::PROPOSE_ROUTE
        } else {
            "/api/evaluate"
        };
        let Some(request) = space_request(route, reached.granted.as_ref(), "text/plain", document)
        else {
            return tool_result(json!("The space's directory entry is malformed."), true);
        };
        let (status, body) = self
            .send(verified, bearer, session, space, request, call)
            .await;
        let context = &reached.context;
        if !status.is_success() {
            let value = parsed(&body);
            // The worker found a key command the source did not spell as
            // one: nothing was written, and the person is asked instead.
            if !confirm
                && [&value["code"], &value["error"]["code"]]
                    .iter()
                    .any(|code| **code == "KEY_COMMAND_NOT_CONFIRMED")
            {
                call.outcome = None;
                return Box::pin(
                    self.evaluate(verified, bearer, session, space, document, true, call),
                )
                .await;
            }
            let reason = reason(&value);
            // A change that would change nothing is not asked: it is said.
            if confirm && value["code"] == "NOTHING_TO_PROPOSE" {
                // Said, not failed.
                call.outcome = None;
                let card = super::propose::nothing(context);
                return json!({
                    "content": [{
                        "type": "text",
                        "text": format!(
                            "Nothing was proposed or written: this document would change \
                             nothing in {} ({reason}).",
                            context.place.label()
                        ),
                    }],
                    "structuredContent": { "card": card.to_value() },
                    "isError": false,
                });
            }
            let mut answer = tool_result(without_revisions(value), true);
            // The model reads the worker's reason; the card says it in
            // words for the person, and never shows the reason itself.
            let card = if unreachable(status) {
                super::propose::not_saved(context)
            } else {
                super::propose::rejected(context, confirm)
            };
            if confirm {
                answer["content"] = json!([{
                    "type": "text",
                    "text": format!("Nothing was proposed or written: {reason}"),
                }]);
            }
            answer["structuredContent"] = json!({ "card": card.to_value() });
            return answer;
        }
        if !confirm {
            let text = notation(&body, true);
            let written = parsed(&body);
            let moved = written["revision_before"] != written["revision_after"];
            let mut evaluation = without_revisions(written);
            let card = super::propose::receipt(context, &evaluation, moved).to_value();
            if let Some(fields) = evaluation.as_object_mut() {
                fields.insert("card".into(), card);
            }
            let mut answer = tool_result(evaluation, false);
            if let Some(text) = text {
                answer["content"] = json!([{ "type": "text", "text": text }]);
            }
            return answer;
        }
        let held = parsed(&body);
        if held["request_passlink"] == true {
            return self
                .share_link(&json!({"space":space}), verified, bearer, call)
                .await;
        }
        let id = held["proposal"]["id"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        let evaluation = without_revisions(held["evaluation"].clone());
        let ask = super::propose::ask(context, &id, &evaluation);
        let dry_run = serde_json::to_vec(&evaluation)
            .ok()
            .and_then(|bytes| notation(&bytes, false))
            .unwrap_or_default();
        let text = format!(
            "Asked the person to confirm in a card: {}. Nothing is written unless they apply it \
             there; the card tells you when they answer. Do not write it again with \
             tonk_evaluate meanwhile. What it would change, as a dry run against {} now:\n{dry_run}",
            ask.say,
            context.place.label(),
        );
        json!({
            "content": [{ "type": "text", "text": text }],
            "structuredContent": {
                "proposal": held["proposal"],
                "evaluation": evaluation,
                "card": ask.to_value(),
            },
            "isError": false,
        })
    }

    /// The connection-bound writer also serves a card reopened on a new MCP transport.
    async fn share_link(
        &self,
        arguments: &Value,
        verified: &Verified,
        bearer: &str,
        call: &mut Call,
    ) -> Value {
        let Some(space) = arguments["space"]
            .as_str()
            .and_then(|s| s.parse::<Did>().ok())
        else {
            return tool_result(json!("Name the space for the passlink."), true);
        };
        let reached = match self
            .reach(verified, bearer, SHARE_SESSION, &space, true, call)
            .await
        {
            Ok(reached) => reached,
            Err(error) => return error,
        };
        if !reached.granted.as_ref().is_some_and(|g| g.share) {
            return tool_result(
                json!(if reached.context.home {
                    "The agent's private space cannot be shared."
                } else {
                    "Reconnect the agent and choose share for this space."
                }),
                true,
            );
        }
        let Some(request) = space_request(
            super::propose::SHARE_ROUTE,
            reached.granted.as_ref(),
            "application/json",
            "{}",
        ) else {
            return tool_result(json!("The space's directory entry is malformed."), true);
        };
        let (status, body) = self
            .send(verified, bearer, SHARE_SESSION, &space, request, call)
            .await;
        let held = parsed(&body);
        let Some(id) = held["proposal"]["id"]
            .as_str()
            .filter(|_| status.is_success())
        else {
            return tool_result(json!("Could not prepare the passlink request."), true);
        };
        use super::card::{Card, Look};
        let context = reached.context;
        let say = format!("Make a passlink for {}?", context.place.label());
        let args = json!({"space":space,"id":id,"share":true});
        let card = Card::ask(context.place, context.role, &say, context.agent)
            .entry("who can join", "anyone who has the link")
            .entry("access", "full space access, including writing and sharing")
            .answer("not now", Look::Ring, super::propose::DISMISS, args.clone())
            .answer("make passlink", Look::Main, super::propose::APPLY, args);
        json!({"content":[{"type":"text","text":format!("{say} Waiting for approval in the card.")}],"structuredContent":{"card":card.to_value()},"isError":false})
    }

    /// `tonk_rename_space` and `tonk_remove_member`: the space's own key
    /// command, held for the person to confirm as `tonk_evaluate` holds it
    /// (see [`super::propose::KEY_COMMANDS`]). Nothing changes until they
    /// apply it in the card.
    async fn key_command(
        &self,
        name: &str,
        arguments: &Value,
        verified: &Verified,
        bearer: &str,
        session: &str,
        call: &mut Call,
    ) -> Value {
        let Some(space) = arguments["space"]
            .as_str()
            .and_then(|space| space.parse::<Did>().ok())
        else {
            call.end(Outcome::Invalid, "bad_space");
            return tool_result(
                json!("`space` is required: an exact subject from tonk_list_spaces."),
                true,
            );
        };
        call.space = Some(space.clone());
        let document = if name == super::propose::RENAME {
            let Some(new) = arguments["name"]
                .as_str()
                .map(str::trim)
                .filter(|new| !new.is_empty())
            else {
                call.end(Outcome::Invalid, "no_name");
                return tool_result(json!("`name` is required: the space's new name."), true);
            };
            if new.chars().count() > super::propose::NAME_LIMIT {
                call.end(Outcome::Invalid, "long_name");
                return tool_result(
                    json!(format!(
                        "`name` is at most {} characters.",
                        super::propose::NAME_LIMIT
                    )),
                    true,
                );
            }
            super::propose::rename_document(space.as_ref(), new)
        } else {
            let Some(member) = arguments["member"]
                .as_str()
                .and_then(|member| member.parse::<Did>().ok())
            else {
                call.end(Outcome::Invalid, "bad_member");
                return tool_result(
                    json!("`member` is required: the member account's DID."),
                    true,
                );
            };
            super::propose::remove_member_document(member.as_ref())
        };
        self.evaluate(verified, bearer, session, &space, &document, true, call)
            .await
    }

    /// `tonk_leave_space`: hold leaving a granted space on the agent
    /// space's writer and answer the ask. Nothing changes until the person
    /// applies it in the card.
    async fn leave_space(
        &self,
        arguments: &Value,
        verified: &Verified,
        bearer: &str,
        session: &str,
        call: &mut Call,
    ) -> Value {
        let Some(space) = arguments["space"]
            .as_str()
            .and_then(|space| space.parse::<Did>().ok())
        else {
            call.end(Outcome::Invalid, "bad_space");
            return tool_result(
                json!("`space` is required: an exact subject from tonk_list_spaces."),
                true,
            );
        };
        call.space = Some(space.clone());
        if &space == verified.agent() {
            call.end(Outcome::Invalid, "own_space");
            return tool_result(
                json!("This is your own space; it cannot be left. Leave a space granted to you."),
                true,
            );
        }
        let reached = match self
            .reach(verified, bearer, session, &space, false, call)
            .await
        {
            Ok(reached) => reached,
            Err(refused) => return refused,
        };
        let body = json!({ "space": space.to_string() }).to_string();
        let Some(request) =
            space_request(super::propose::LEAVE_ROUTE, None, "application/json", &body)
        else {
            return tool_result(json!("The request is malformed."), true);
        };
        let agent = verified.agent().clone();
        let (status, body) = self
            .send(verified, bearer, session, &agent, request, call)
            .await;
        let held = parsed(&body);
        let Some(id) = held["proposal"]["id"]
            .as_str()
            .filter(|_| status.is_success())
        else {
            return tool_result(
                json!(format!("Could not ask to leave: {}", reason(&held))),
                true,
            );
        };
        let context = &reached.context;
        let ask = super::propose::leave_ask(context, id, agent.as_ref());
        json!({
            "content": [{
                "type": "text",
                "text": format!(
                    "Asked the person to confirm in a card: {}. Nothing changes unless they \
                     confirm there; the card tells you when they answer.",
                    ask.say
                ),
            }],
            "structuredContent": { "card": ask.to_value() },
            "isError": false,
        })
    }

    /// `tonk_proposal_apply` and `tonk_proposal_dismiss`, which the card
    /// calls with the person's answer.
    async fn answer_proposal(
        &self,
        name: &str,
        arguments: &Value,
        verified: &Verified,
        bearer: &str,
        session: &str,
        call: &mut Call,
    ) -> Value {
        let sharing = arguments["share"] == true;
        let session = if sharing { SHARE_SESSION } else { session };
        let apply = name == super::propose::APPLY;
        let Some(space) = arguments["space"]
            .as_str()
            .and_then(|space| space.parse::<Did>().ok())
        else {
            return tool_result(json!("Name the proposal's space."), true);
        };
        let Some(id) = arguments["id"].as_str().filter(|id| !id.is_empty()) else {
            return tool_result(json!("Name the proposal."), true);
        };
        let reached = match self
            .reach(verified, bearer, session, &space, true, call)
            .await
        {
            Ok(reached) => reached,
            Err(refused) => return refused,
        };
        if sharing && apply && !reached.granted.as_ref().is_some_and(|g| g.share) {
            return tool_result(json!("This connection no longer has sharing access."), true);
        }
        // A held leave names the space it leaves; read it while the agent
        // still holds it, so the answer can name it.
        let leaving = match arguments["leave"].as_str() {
            None => None,
            Some(target) => {
                let Ok(target) = target.parse::<Did>() else {
                    return tool_result(json!("Name the space being left."), true);
                };
                match self
                    .reach(verified, bearer, session, &target, false, call)
                    .await
                {
                    Ok(target) => Some(target.context),
                    Err(refused) => return refused,
                }
            }
        };
        let route = if apply {
            super::propose::APPLY_ROUTE
        } else {
            super::propose::DISMISS_ROUTE
        };
        let body = json!({ "id": id }).to_string();
        let Some(request) =
            space_request(route, reached.granted.as_ref(), "application/json", &body)
        else {
            return tool_result(json!("The space's directory entry is malformed."), true);
        };
        let (status, body) = self
            .send(verified, bearer, session, &space, request, call)
            .await;
        let context = &reached.context;
        let label = context.place.label();
        let card = |card: super::card::Card, text: String, error: bool| {
            json!({
                "content": [{ "type": "text", "text": text }],
                "structuredContent": { "card": card.to_value() },
                "isError": error,
            })
        };
        if status == StatusCode::GONE {
            return card(
                super::propose::gone(context),
                format!(
                    "The person answered a proposal for {label} that was already answered or had \
                     lapsed; nothing was written. Propose it again if they still want it."
                ),
                true,
            );
        }
        if apply && status == StatusCode::PRECONDITION_FAILED {
            // The writer held the same change again at the space's new
            // head, when it still previews, for the person to choose.
            let moved = parsed(&body);
            let again = moved["proposal"]["id"].as_str().map(|id| {
                (
                    id.to_owned(),
                    without_revisions(moved["evaluation"].clone()),
                )
            });
            return card(
                super::propose::moved(
                    context,
                    again
                        .as_ref()
                        .map(|(id, evaluation)| (id.as_str(), evaluation)),
                ),
                format!(
                    "The person applied the change in {label}, but the space changed after the \
                     preview they saw, so nothing was written. The card asks them to keep what \
                     is there now or use the change anyway; wait for their answer."
                ),
                true,
            );
        }
        if let (Some(target), true) = (&leaving, status.is_success()) {
            let name = target.place.label();
            let space = &target.place.did;
            return if apply {
                card(
                    super::propose::left(target),
                    format!(
                        "The person confirmed: you left {name} (space {space}). It is no longer \
                         in tonk_list_spaces; what you added stays in it."
                    ),
                    false,
                )
            } else {
                card(
                    super::propose::stayed(target),
                    format!(
                        "The person chose to keep you in {name}. Nothing changed. Do not ask \
                         again unless they bring it up."
                    ),
                    false,
                )
            };
        }
        if !status.is_success() {
            let reason = reason(&parsed(&body));
            let shown = if unreachable(status) {
                super::propose::not_saved(context)
            } else {
                super::propose::rejected(context, false)
            };
            return card(
                shown,
                format!(
                    "The person {} the change in {label}, but the space did not confirm it: \
                     {reason}. Query the space before proposing it again; never replay it \
                     automatically.",
                    if apply { "applied" } else { "declined" }
                ),
                true,
            );
        }
        if !apply {
            return card(
                super::propose::dismissed(context),
                format!(
                    "The person chose not to apply the change in {label}. Nothing was written. \
                     Do not propose it again unless they bring it up."
                ),
                false,
            );
        }
        let written = parsed(&body);
        if let Some(link) = written["passlink"].as_str() {
            let message = format!("Created a passlink for {label}. Copy it from the card.");
            let receipt = super::card::Card::strip(
                Some(context.place.clone()),
                context.role,
                &message,
                context.agent.clone(),
            );
            let mut result = card(receipt, message, false);
            result["_meta"] = json!({"passlink":link});
            return result;
        }
        let moved = written["revision_before"] != written["revision_after"];
        let evaluation = without_revisions(written);
        let receipt = super::propose::receipt(context, &evaluation, moved);
        let mut text = format!(
            "The person applied the change: {} (space {space}).",
            receipt.say
        );
        if let Some(notation) = notation(&body, true) {
            text.push('\n');
            text.push_str(&notation);
        }
        let mut answer = card(receipt, text, false);
        answer["structuredContent"]["evaluation"] = evaluation;
        answer
    }

    /// The space a write acts on, as a card names it, or the tool's
    /// refusal: a tell, with no role where the connection cannot read the
    /// space.
    async fn reach(
        &self,
        verified: &Verified,
        bearer: &str,
        session: &str,
        space: &Did,
        write: bool,
        call: &mut Call,
    ) -> Result<Reached, Value> {
        let access = match self.access(verified, bearer, session, call).await {
            Ok(access) => access,
            Err(error) => return Err(tool_result(json!(error), true)),
        };
        let agent = super::card::Agent {
            did: verified.agent().to_string(),
            name: access
                .get(verified.agent())
                .and_then(|own| own.name.clone()),
        };
        let home = space == verified.agent();
        let held = access.get(space);
        let place = super::card::Place {
            did: space.to_string(),
            name: held.and_then(|held| held.name.clone()),
            item: None,
        };
        let role = held.filter(|held| held.read).map(|held| {
            if home || held.write {
                super::card::Role::Write
            } else {
                super::card::Role::Read
            }
        });
        let context = super::propose::Context {
            place,
            role: if home {
                Some(super::card::Role::Write)
            } else {
                role
            },
            agent,
            home,
            origin: self.origin.to_owned(),
        };
        if home {
            return Ok(Reached {
                granted: None,
                context,
            });
        }
        if let Some((kind, refusal)) = refusal(held, space, write) {
            call.end(Outcome::Refused, kind);
            // The model reads the refusal; the card says it for the person.
            let card = match held {
                Some(held) if held.read => super::propose::read_only(&context),
                Some(held) => super::propose::no_access(&context, held.lapsed > 0),
                None => super::propose::no_access(&context, false),
            };
            return Err(json!({
                "content": [{ "type": "text", "text": refusal }],
                "structuredContent": { "card": card.to_value() },
                "isError": true,
            }));
        }
        Ok(Reached {
            granted: held.cloned(),
            context,
        })
    }

    /// Send `request` to the writer of `space`, and read its answer.
    ///
    /// The request carries `call`'s trace, `call` records the writer's
    /// steps, and a failure ends `call` with the writer's code.
    async fn send(
        &self,
        verified: &Verified,
        bearer: &str,
        session: &str,
        space: &Did,
        mut request: Request<Body>,
        call: &mut Call,
    ) -> (StatusCode, axum::body::Bytes) {
        if let Ok(trace) = HeaderValue::from_str(&call.trace) {
            request.headers_mut().insert(TRACE_HEADER, trace);
        }
        call.steps.lap("prepare");
        let response = self
            .writers
            .call(verified, bearer, session, space, request)
            .await;
        call.steps.lap("writer");
        call.steps
            .extend_within("writer", Steps::of(response.headers()));
        let status = response.status();
        let body = response
            .into_body()
            .collect()
            .await
            .map(|body| body.to_bytes())
            .unwrap_or_default();
        if !status.is_success() {
            let kind = serde_json::from_slice::<Value>(&body)
                .ok()
                .and_then(|body| body["code"].as_str().and_then(writer_code))
                .unwrap_or_else(|| format!("http_{}", status.as_u16()));
            call.end(writer_outcome(status), &kind);
        }
        (status, body)
    }

    /// `events/subscribe` (`subscribe`) or `events/unsubscribe`. A
    /// subscription watches as this connection, so it needs read access to
    /// its space now, and keeps it only while each read is still allowed.
    async fn subscription(
        &self,
        subscribe: bool,
        params: &Value,
        verified: &Verified,
        bearer: &str,
        session: &str,
    ) -> Result<Value, Value> {
        let subscriptions = self
            .subscriptions
            .expect("events are offered only with subscriptions");
        let request = super::events::parse(params, subscribe)?;
        let id = super::events::subscription_id(verified.agent(), &request);
        let failed = |message: String| json!({ "code": -32603, "message": message });
        if !subscribe {
            subscriptions.unsubscribe(&id).await.map_err(failed)?;
            return Ok(json!({}));
        }
        if &request.space != verified.agent() {
            let mut call = Call {
                trace: telemetry::trace(),
                began: tonk_common::diagnostics::now_ms(),
                steps: Steps::start(),
                outcome: None,
                space: Some(request.space.clone()),
            };
            let access = self.access(verified, bearer, session, &mut call).await;
            let access = access.map_err(failed)?;
            if let Some((_, refusal)) = refusal(access.get(&request.space), &request.space, false) {
                return Err(json!({ "code": -32602, "message": refusal }));
            }
        }
        let expires_ms = super::events::unix_ms() + request.ttl_ms;
        let subscription = super::events::Subscription {
            id: id.clone(),
            space: request.space.to_string(),
            handle: request.handle,
            url: request.url,
            secret: request.secret.unwrap_or_default(),
            expires_ms,
            origin: self.origin.to_owned(),
        };
        subscriptions
            .subscribe(&subscription, bearer, session)
            .await
            .map_err(|refusal| {
                json!({
                    "code": super::events::CALLBACK_ENDPOINT_ERROR,
                    "message": refusal.message,
                    "data": { "reason": refusal.reason },
                })
            })?;
        Ok(json!({
            "id": id,
            "refreshBefore": super::events::iso(expires_ms),
            "cursor": null,
            "truncated": false,
        }))
    }

    /// Read the memos `subscription` watches for, as the connection
    /// `bearer` with MCP session `session`, through the same checks as
    /// `tonk_query`; answer their events, each with its memo.
    pub async fn poll(
        &self,
        subscription: &super::events::Subscription,
        bearer: &str,
        session: &str,
    ) -> Result<Vec<(String, Value)>, PollError> {
        let verified = verify(bearer).await.map_err(PollError::Refused)?;
        let params = json!({
            "name": "tonk_query",
            "arguments": {
                "space": subscription.space,
                "document": super::events::query(&subscription.handle),
                "limit": 1000,
            },
        });
        let mut call = Call {
            trace: telemetry::trace(),
            began: tonk_common::diagnostics::now_ms(),
            steps: Steps::start(),
            outcome: None,
            space: None,
        };
        let result = self
            .call_tool(&verified, bearer, session, &params, &mut call)
            .await;
        if result["isError"] == json!(true) {
            let message = result["content"][0]["text"]
                .as_str()
                .unwrap_or("the query failed")
                .to_owned();
            return Err(match call.outcome {
                Some((Outcome::Refused, _)) => PollError::Refused(message),
                _ => PollError::Failed(message),
            });
        }
        Ok(super::events::mentions(
            &result["structuredContent"],
            subscription,
        ))
    }

    /// What the agent space reaches, as its own writer reads it.
    async fn access(
        &self,
        verified: &Verified,
        bearer: &str,
        session: &str,
        call: &mut Call,
    ) -> Result<AgentAccess, String> {
        let request = Request::builder()
            .method(Method::GET)
            .uri(ACCESS_ROUTE)
            .header(TRACE_HEADER, &call.trace)
            .body(Body::empty())
            .expect("static request");
        let response = self
            .writers
            .call(verified, bearer, session, verified.agent(), request)
            .await;
        call.steps.lap("access");
        call.steps
            .extend_within("access", Steps::of(response.headers()));
        let status = response.status();
        let body = response
            .into_body()
            .collect()
            .await
            .map(|body| body.to_bytes())
            .unwrap_or_default();
        if !status.is_success() {
            // A refusal (the session's own grant revoked) is recorded as
            // one, with the writer's code; anything else failed.
            if writer_outcome(status) == Outcome::Refused {
                let code = serde_json::from_slice::<Value>(&body)
                    .ok()
                    .and_then(|body| body["code"].as_str().and_then(writer_code));
                call.end(
                    Outcome::Refused,
                    code.as_deref().unwrap_or("access_refused"),
                );
            } else {
                call.end(Outcome::Error, "access");
            }
            return Err(format!(
                "Could not read this agent's spaces from its own space ({status}): {}. Try \
                 again; if it persists, ask the user to reconnect.",
                String::from_utf8_lossy(&body)
            ));
        }
        serde_json::from_slice(&body).map_err(|error| {
            call.end(Outcome::Error, "access_unreadable");
            format!("The agent space answered unreadable grants: {error}")
        })
    }

    fn unauthorized(&self, reason: &str) -> Response<Body> {
        let mut response = plain(StatusCode::UNAUTHORIZED, reason);
        let challenge = format!(
            "Bearer resource_metadata=\"{}/.well-known/oauth-protected-resource/mcp\"",
            self.origin.trim_end_matches('/')
        );
        if let Ok(value) = HeaderValue::from_str(&challenge) {
            response
                .headers_mut()
                .insert(header::WWW_AUTHENTICATE, value);
        }
        response
    }
}

/// Why a tool may not act on `space`, open to `access`, if it may not: a
/// reason to record, and the message to answer.
fn refusal(
    access: Option<&SpaceAccess>,
    space: &Did,
    write: bool,
) -> Option<(&'static str, String)> {
    let Some(access) = access else {
        return Some((
            "no_access",
            format!(
                "This connection has no access to {space}. Use a subject from tonk_list_spaces, \
             or ask the person to grant you this space."
            ),
        ));
    };
    if !access.read {
        return Some(if access.lapsed > 0 {
            (
                "lapsed",
                format!("Access to {space} has lapsed. Ask the person to grant it to you again."),
            )
        } else {
            ("no_read", format!("This connection cannot read {space}."))
        });
    }
    if write && !access.write {
        return Some((
            "read_only",
            format!(
                "This connection may only read {space}; tonk_evaluate is refused. Ask the user \
             for write access."
            ),
        ));
    }
    None
}

/// A space a write reaches: the grant it goes through (none for the
/// agent space), and what its card says.
struct Reached {
    granted: Option<SpaceAccess>,
    context: super::propose::Context,
}

/// A `POST` of `body` to the writer route `path`, carrying the grants and
/// address of `granted`, or `None` when they do not make headers.
fn space_request(
    path: &str,
    granted: Option<&SpaceAccess>,
    content_type: &str,
    body: &str,
) -> Option<Request<Body>> {
    let mut request = Request::builder()
        .method(Method::POST)
        .uri(path)
        .header(header::CONTENT_TYPE, content_type);
    if let Some(granted) = granted {
        request = request.header(GRANTS_HEADER, granted.grants.join(","));
        if let Some(address) = &granted.address {
            request = request.header(ADDRESS_HEADER, address);
        }
    }
    request.body(Body::from(body.to_owned())).ok()
}

/// Whether a writer's failure `status` means the space could not be
/// reached (a pull, a push or the writer itself failed), rather than that
/// it refused the document.
fn unreachable(status: StatusCode) -> bool {
    matches!(
        status,
        StatusCode::BAD_GATEWAY | StatusCode::SERVICE_UNAVAILABLE | StatusCode::GATEWAY_TIMEOUT
    )
}

/// A writer's answer as JSON, or as a string when it is not.
fn parsed(body: &[u8]) -> Value {
    serde_json::from_slice::<Value>(body).unwrap_or_else(|_| json!(String::from_utf8_lossy(body)))
}

/// The reason a writer's refusal gives, for a person.
fn reason(value: &Value) -> String {
    value["error"]
        .as_str()
        .or_else(|| value["message"].as_str())
        .or_else(|| value.as_str())
        .map(str::to_owned)
        .unwrap_or_else(|| value.to_string())
}

/// What `tonk_list_spaces` answers: the agent space first, marked
/// `home`, then each granted space in force.
fn list_spaces(access: &AgentAccess) -> Vec<Value> {
    let mut listed: Vec<(&String, &SpaceAccess)> = access
        .spaces
        .iter()
        // A space whose every grant lapsed is named by the tool error a
        // call on it gets, not listed.
        .filter(|(_, access)| access.read)
        .collect();
    listed.sort_by_key(|(_, access)| !access.agent);
    listed
        .into_iter()
        .map(|(space, access)| {
            let mut entry = json!({
                "subject": space,
                "access": if access.write { "write" } else { "read" },
            });
            if let Some(name) = &access.name {
                entry["name"] = json!(name);
            }
            if let Some(expires) = access.expires {
                entry["expires"] = json!(super::access::rfc3339(expires));
            }
            if access.share {
                entry["canShare"] = json!(true);
            }
            if access.agent {
                entry["home"] = json!(true);
                entry["about"] = json!(HOME);
            }
            entry
        })
        .collect()
}

/// The manual for this connection, in place of the shared agent manual,
/// which is written for a single attached space and hosts that render views.
const HOSTED: &str = include_str!("mcp/guide-hosted.md");

/// The server instructions: the hosted manual, naming where Tonk is open.
fn instructions(origin: &str) -> String {
    HOSTED.replace("{origin}", origin.trim_end_matches('/'))
}

/// Rows a query answers when the model names no `limit`; the answer says
/// how to read the next page.
const DEFAULT_LIMIT: u64 = 100;

/// A worker answer in Tonk notation, as `tonk eval` prints it: the
/// envelope, then each expression's matches as re-submittable notation,
/// then how to read the next page if there is one.
fn notation(body: &[u8], write: bool) -> Option<String> {
    let response: output::EvaluateResponse = serde_json::from_slice(body).ok()?;
    let mut answer = output::render(&response, output::Format::Notation, false).ok()?;
    let page: Value = serde_json::from_slice(body).ok()?;
    let mut note = |line: String| {
        if !answer.ends_with('\n') {
            answer.push('\n');
        }
        answer.push_str(&line);
    };
    // A read-back pasted into tonk_evaluate without its `!` evaluates as a
    // query and succeeds, so say plainly that it wrote nothing.
    if write && response.commits.claims == 0 {
        note(
            "# Nothing was written: this document asserts nothing. Only a `concept!:` \
             head (with `!`) or a command writes; without `!` a document only reads.\n"
                .to_owned(),
        );
    }
    if let Some(next) = page["page"]["next"].as_str() {
        note(format!(
            "# More rows: call tonk_query again with cursor: \"{next}\"\n"
        ));
    }
    Some(answer)
}

/// `answer` without the raw revision bytes the worker reports, which tell
/// the model nothing and cost it about 1.5 KB a call.
fn without_revisions(mut answer: Value) -> Value {
    if let Some(fields) = answer.as_object_mut() {
        fields.remove("revision_before");
        fields.remove("revision_after");
    }
    answer
}

/// The manuals as `tonk://guide/<topic>` resources.
fn guide_resources() -> Vec<Value> {
    guide::TOPICS
        .iter()
        .map(|topic| {
            json!({
                "uri": format!("tonk://guide/{topic}"),
                "name": topic,
                "description": guide::description(topic).unwrap_or_default(),
                "mimeType": "text/markdown",
            })
        })
        .collect()
}

/// The manual a `tonk://guide/<topic>` resource names.
fn read_guide(uri: &str) -> Option<Value> {
    let body = match uri.strip_prefix("tonk://guide/")? {
        "agent" => HOSTED,
        topic => guide::topic(topic)?,
    };
    Some(json!({
        "contents": [{ "uri": uri, "mimeType": "text/markdown", "text": body }],
    }))
}

/// Share proposals survive a fresh transport on the same OAuth connection.
const SHARE_SESSION: &str = "tonk/share-links";

/// How a listing describes the agent's own space to the model.
const HOME: &str = "This connection's own space. Only this connection writes \
here unless it is shared: save things here when the person asks to keep them. \
The other spaces are the ones the person granted, with the access shown.";

/// The offered tools, from the shared catalog, with `space` added to the
/// scoped ones.
pub fn tools() -> Vec<Value> {
    let catalog: Value = serde_json::from_str(CATALOG).expect("valid tool catalog");
    catalog["tools"]
        .as_array()
        .expect("catalog lists tools")
        .iter()
        .filter(|tool| TOOLS.contains(&tool["name"].as_str().unwrap_or_default()))
        .map(|tool| {
            let mut tool = tool.clone();
            let name = tool["name"].as_str().unwrap_or_default().to_owned();
            if name == "tonk_query" {
                tool["description"] = json!(
                    "Read a space with inline Tonk notation (https://tonk-labs.github.io/docs/notation.html); never \
                     changes anything. Name the space by its exact subject from \
                     tonk_list_spaces. Query concept: for schema and read tonk_guide for \
                     notation. Select the fields you need and use exact saved entity URIs."
                );
            }
            if name == "tonk_evaluate" {
                tool["description"] = json!(
                    "Add or update data in a writable space using inline Tonk notation assertions \
                     (https://tonk-labs.github.io/docs/notation.html). Each write runs \
                     once and returns after it is saved. Needs write access to the \
                     space (see tonk_list_spaces). Read tonk_guide (notation, views, events) \
                     before authoring unfamiliar schemas or views. If a response is lost, query \
                     before trying again; never replay automatically. With confirm: true \
                     nothing is written: the person sees what the change would do in a card \
                     and applies or declines it there. Use it for many changes at once, for \
                     changes others will see that are hard to undo, or when the person asked \
                     to confirm first."
                );
                tool["inputSchema"]["properties"]["confirm"] = json!({
                    "type": "boolean",
                    "default": false,
                    "description": "Propose the change for the person to confirm instead of \
                        writing it.",
                });
                tool["_meta"] = super::card::tool_meta();
            }
            if name == "tonk_list_spaces" {
                tool["description"] = json!(
                    "List the spaces you can use. The first, marked home, is your own space: \
                     it is yours to read and write, and it records the spaces the user granted \
                     you. Each other entry is a granted space with its name when the user gave \
                     one, its access (read or write) and when that access expires. Use \
                     the exact subject as the space argument of tonk_query and tonk_evaluate."
                );
            }
            if SCOPED.contains(&name.as_str()) {
                tool["inputSchema"]["properties"]["space"] = json!({
                    "type": "string",
                    "pattern": "^did:key:[A-Za-z0-9]+$",
                    "description": "Exact subject returned by tonk_list_spaces.",
                });
                if let Some(required) = tool["inputSchema"]["required"].as_array_mut() {
                    required.push(json!("space"));
                }
            }
            if name == "tonk_query" {
                tool["inputSchema"]["properties"]["limit"] = json!({
                    "type": "integer",
                    "minimum": 1,
                    "description": "Most rows to answer; a larger read is paged.",
                });
                tool["inputSchema"]["properties"]["cursor"] = json!({
                    "type": "string",
                    "description": "The `page.next` of the previous answer, to read the next page.",
                });
            }
            tool
        })
        .collect()
}

fn tool_result(result: Value, error: bool) -> Value {
    let text = match &result {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    };
    let mut answer = json!({
        "content": [{ "type": "text", "text": text }],
        "isError": error,
    });
    // MCP requires structured content to be an object.
    if !error && result.is_object() {
        answer["structuredContent"] = result;
    }
    answer
}

fn rpc(status: StatusCode, value: Value) -> Response<Body> {
    let mut response = Response::new(Body::from(value.to_string()));
    *response.status_mut() = status;
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    response
}

fn plain(status: StatusCode, message: &str) -> Response<Body> {
    rpc(status, json!({ "error": message }))
}

fn accepted() -> Response<Body> {
    let mut response = Response::new(Body::empty());
    *response.status_mut() = StatusCode::ACCEPTED;
    response
}

#[cfg(test)]
mod tests;
