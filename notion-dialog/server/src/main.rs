mod access;
mod commands;
mod filter;
mod formula;
mod identity;
mod markdown;
mod mcp;
mod mirror;
mod model;
mod order;
mod schema;
mod seed;
mod store;
mod text;
mod textbench;
mod workflow;

use std::path::PathBuf;
use std::sync::Arc;

use anyhow::Result;
use axum::Router;
use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use futures_util::stream::Stream;
use serde_json::{Value as Json, json};

use crate::access::{Access, Level};
use crate::model::App;

#[derive(Clone)]
pub struct Ctx {
    app: Arc<App>,
    access: Arc<Access>,
    /// The keeper of the data directory, when one started the server.
    mirror: Option<Arc<mirror::Mirror>>,
    web: PathBuf,
    /// Where members reach the server, e.g. `https://host.example`: used in
    /// invite links and accepted as a request origin.
    public: String,
}

struct Options {
    data: String,
    port: u16,
    web: PathBuf,
    seed: bool,
    public: Option<String>,
    listen: String,
}

fn options() -> Options {
    let mut opts = Options {
        data: "data".into(),
        port: 4100,
        web: PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../web"),
        seed: true,
        public: None,
        listen: "127.0.0.1".into(),
    };
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--data" => {
                opts.data = args.get(i + 1).cloned().unwrap_or(opts.data);
                i += 1;
            }
            "--port" => {
                opts.port = args
                    .get(i + 1)
                    .and_then(|p| p.parse().ok())
                    .unwrap_or(opts.port);
                i += 1;
            }
            "--web" => {
                opts.web = args.get(i + 1).map(PathBuf::from).unwrap_or(opts.web);
                i += 1;
            }
            "--no-seed" => opts.seed = false,
            "--public-url" => {
                opts.public = args.get(i + 1).map(|u| u.trim_end_matches('/').to_string());
                i += 1;
            }
            "--listen" => {
                opts.listen = args.get(i + 1).cloned().unwrap_or(opts.listen);
                i += 1;
            }
            "-h" | "--help" => {
                println!(
                    "notion-dialog [--data DIR] [--port 4100] [--web DIR] [--no-seed]\n\
                     \x20             [--public-url URL] [--listen ADDR]\n\n\
                     A Notion-style workspace stored in a dialog-db repository at DIR.\n\
                     Web UI at http://localhost:PORT, MCP at http://localhost:PORT/mcp.\n\
                     Members sign in with passkeys. Until someone has claimed the\n\
                     workspace, the server prints a link that makes whoever opens it\n\
                     first the owner; NOTION_DIALOG_SIGN_IN_CODE sets that link's secret.\n\
                     --public-url is the address members use (for a tunnel or proxy);\n\
                     passkeys are bound to its host.\n\
                     --listen is the address to serve on (127.0.0.1; 0.0.0.0 in a container)."
                );
                std::process::exit(0);
            }
            _ => {}
        }
        i += 1;
    }
    opts
}

#[tokio::main]
async fn main() -> Result<()> {
    let opts = options();
    let addr = format!("{}:{}", opts.listen, opts.port);
    // A keeper outside the container holds the data directory: take it
    // back before opening anything (see `mirror`).
    let mirror = match std::env::var("NOTION_DIALOG_MIRROR_KEY") {
        Ok(key) if !key.is_empty() => {
            let restored = if std::env::var_os("NOTION_DIALOG_RESTORE").is_some() {
                mirror::restore(&addr, &opts.data, &key).await?
            } else {
                Default::default()
            };
            Some(Arc::new(mirror::Mirror::new(&opts.data, key, restored)))
        }
        _ => None,
    };
    let store = store::Store::open(&opts.data).await?;
    let app = Arc::new(App::new(store));
    if opts.seed {
        seed::seed_if_empty(&app).await?;
    }
    // Version history reads the workspace's whole history once, which takes
    // seconds on a big one; do that now rather than when someone opens it.
    tokio::spawn({
        let app = app.clone();
        async move {
            if let Err(e) = app.store.block_history().await {
                eprintln!("reading history ahead failed: {e:#}");
            }
        }
    });
    let access = Arc::new(Access::open(&opts.data).await?);
    // Passkeys need a host name: WebAuthn refuses an IP address.
    let local = format!("http://localhost:{}", opts.port);
    let public = opts.public.clone().unwrap_or(local);
    let ctx = Ctx {
        app,
        access,
        mirror,
        web: opts.web,
        public,
    };
    if ctx.access.owner().await.is_none() {
        let code = std::env::var("NOTION_DIALOG_SIGN_IN_CODE")
            .ok()
            .filter(|code| !code.is_empty())
            .unwrap_or_else(|| {
                let bytes: [u8; 24] = rand::random();
                bytes.iter().map(|b| format!("{b:02x}")).collect()
            });
        ctx.access.bootstrap(&code).await?;
        println!(
            "  claim this workspace (the first passkey to open it becomes its owner):\n  {}/join#{code}",
            ctx.public
        );
    }
    let router = Router::new()
        .route("/auth/me", get(identity::me))
        .route("/auth/challenge", post(identity::challenge))
        .route("/auth/claim", post(identity::claim))
        .route("/auth/unlock", post(identity::unlock))
        .route("/auth/session", post(identity::session))
        .route("/auth/signout", post(identity::signout))
        .route("/auth/roster", get(identity::roster))
        .route("/auth/invite", post(identity::invite))
        .route("/auth/agent", post(identity::agent))
        .route("/auth/revoke", post(identity::revoke))
        .route("/auth/remove", post(identity::remove))
        .route("/auth/passkey", post(identity::passkey))
        .route("/api/commands", get(list_commands))
        .route("/api/events", get(events))
        .route("/api/{command}", post(api))
        .route("/_mirror/{op}", post(mirror_route))
        .route("/mcp", post(mcp_post).get(mcp_get).delete(mcp_get))
        .fallback(get(static_file))
        .with_state(ctx);
    let listener = tokio::net::TcpListener::bind(&addr).await?;
    println!("notion-dialog: data in {}", opts.data);
    println!("  web  http://{addr}");
    println!("  mcp  http://{addr}/mcp");
    axum::serve(listener, router).await?;
    Ok(())
}

/// Refuse browser requests from other sites (DNS rebinding, CSRF):
/// a request carrying an Origin must come from this server.
pub fn same_origin(ctx: &Ctx, headers: &HeaderMap) -> bool {
    match headers.get(header::ORIGIN).and_then(|o| o.to_str().ok()) {
        None => true,
        Some(origin) if origin == ctx.public => true,
        Some(origin) => {
            let host = origin
                .trim_start_matches("http://")
                .trim_start_matches("https://")
                .split(':')
                .next()
                .unwrap_or("");
            matches!(host, "127.0.0.1" | "localhost" | "[::1]")
        }
    }
}

pub fn json_response(status: StatusCode, body: Json) -> Response {
    (
        status,
        [(header::CONTENT_TYPE, "application/json")],
        body.to_string(),
    )
        .into_response()
}

/// The keeper's routes: a snapshot of what changed, content files by
/// name, and acknowledging a snapshot.
async fn mirror_route(
    State(ctx): State<Ctx>,
    Path(op): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let Some(mirror) = ctx.mirror.as_ref().filter(|m| m.allowed(&headers)) else {
        return (StatusCode::NOT_FOUND, "not found").into_response();
    };
    let result = async {
        match op.as_str() {
            "state" => Ok(json!({ "phase": "serving" }).to_string().into_bytes()),
            "snapshot" => {
                let _held = ctx.app.store.hold_writes().await;
                Ok(mirror.snapshot().await?.to_string().into_bytes())
            }
            "files" => {
                let paths: Vec<String> = serde_json::from_slice(&body)?;
                mirror.files(&paths)
            }
            "ack" => {
                let id: String = serde_json::from_slice(&body)?;
                Ok(json!({ "acked": mirror.ack(&id).await? })
                    .to_string()
                    .into_bytes())
            }
            _ => anyhow::bail!("no mirror operation {op}"),
        }
    }
    .await;
    match result {
        Ok(bytes) => (StatusCode::OK, bytes).into_response(),
        Err(e) => json_response(
            StatusCode::BAD_REQUEST,
            json!({ "error": format!("{e:#}") }),
        ),
    }
}

async fn list_commands() -> Response {
    let list: Vec<Json> = commands::catalog()
        .into_iter()
        .map(|c| json!({ "name": c.name, "title": c.title, "description": c.description, "input": c.schema, "read_only": c.read_only }))
        .collect();
    json_response(StatusCode::OK, json!(list))
}

async fn api(
    State(ctx): State<Ctx>,
    Path(command): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if !same_origin(&ctx, &headers) {
        return json_response(
            StatusCode::FORBIDDEN,
            json!({ "error": "cross-origin request refused" }),
        );
    }
    let Some(me) = identity::caller(&ctx, &headers).await else {
        return identity::unauthorized();
    };
    if !commands::is_read(&command) && me.session.level < Level::Write {
        return json_response(
            StatusCode::FORBIDDEN,
            json!({ "error": "you have read-only access to this workspace" }),
        );
    }
    let args: Json = if body.is_empty() {
        json!({})
    } else {
        match serde_json::from_slice(&body) {
            Ok(v) => v,
            Err(e) => {
                return json_response(
                    StatusCode::BAD_REQUEST,
                    json!({ "error": format!("bad JSON: {e}") }),
                );
            }
        }
    };
    let origin = headers
        .get("x-client")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("web")
        .chars()
        .take(64)
        .collect::<String>();
    let started = std::time::Instant::now();
    let result = model::ORIGIN
        .scope(
            origin,
            crate::store::AUTHOR.scope(me.member.id, commands::run(&ctx.app, &command, args)),
        )
        .await;
    log_request(&command, started.elapsed());
    match result {
        Ok(result) => json_response(StatusCode::OK, json!({ "result": result })),
        Err(e) => json_response(
            StatusCode::BAD_REQUEST,
            json!({ "error": format!("{e:#}") }),
        ),
    }
}

/// Slow requests are logged, so a sluggish session leaves a trace; set
/// NOTION_DIALOG_TRACE to log every request.
fn log_request(command: &str, took: std::time::Duration) {
    static TRACE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let trace = *TRACE.get_or_init(|| std::env::var_os("NOTION_DIALOG_TRACE").is_some());
    if trace || took >= std::time::Duration::from_millis(250) {
        eprintln!("{command} {}ms", took.as_millis());
    }
}

async fn events(State(ctx): State<Ctx>, headers: HeaderMap) -> Response {
    if identity::caller(&ctx, &headers).await.is_none() {
        return identity::unauthorized();
    }
    event_stream(ctx).into_response()
}

fn event_stream(ctx: Ctx) -> Sse<impl Stream<Item = Result<Event, std::convert::Infallible>>> {
    let rx = ctx.app.events.subscribe();
    let stream = futures_util::stream::unfold(rx, |mut rx| async move {
        match rx.recv().await {
            Ok(msg) => Some((Ok(Event::default().data(msg)), rx)),
            Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                Some((Ok(Event::default().data("{\"command\":\"lagged\"}")), rx))
            }
            Err(_) => None,
        }
    });
    Sse::new(stream).keep_alive(KeepAlive::default())
}

async fn mcp_post(State(ctx): State<Ctx>, headers: HeaderMap, body: Bytes) -> Response {
    if !same_origin(&ctx, &headers) {
        return json_response(
            StatusCode::FORBIDDEN,
            json!({ "error": "cross-origin request refused" }),
        );
    }
    let Some(me) = identity::caller(&ctx, &headers).await else {
        return identity::unauthorized();
    };
    let can_write = me.session.level >= Level::Write;
    crate::store::AUTHOR
        .scope(me.member.id, mcp_messages(ctx, body, can_write))
        .await
}

async fn mcp_messages(ctx: Ctx, body: Bytes, can_write: bool) -> Response {
    let message: Json = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(e) => {
            return json_response(
                StatusCode::BAD_REQUEST,
                json!({ "jsonrpc": "2.0", "id": null, "error": { "code": -32700, "message": format!("parse error: {e}") } }),
            );
        }
    };
    if let Json::Array(items) = message {
        let mut out = Vec::new();
        for item in items {
            if let Some(r) = mcp::handle(&ctx.app, item, can_write).await {
                out.push(r);
            }
        }
        if out.is_empty() {
            return StatusCode::ACCEPTED.into_response();
        }
        return json_response(StatusCode::OK, json!(out));
    }
    match mcp::handle(&ctx.app, message, can_write).await {
        Some(r) => json_response(StatusCode::OK, r),
        None => StatusCode::ACCEPTED.into_response(),
    }
}

async fn mcp_get() -> Response {
    (
        StatusCode::METHOD_NOT_ALLOWED,
        "this MCP server answers POST only",
    )
        .into_response()
}

async fn static_file(State(ctx): State<Ctx>, uri: axum::http::Uri) -> Response {
    let path = uri.path().trim_start_matches('/');
    let safe = !path
        .split('/')
        .any(|seg| seg == ".." || seg.starts_with('.'));
    // The board's script and styles live with its crate.
    let board = path
        .strip_prefix("board/")
        .filter(|_| safe)
        .map(|rest| ctx.web.join("../board/web").join(rest));
    let candidate = board.unwrap_or_else(|| {
        ctx.web.join(if path.is_empty() || !safe {
            "index.html"
        } else {
            path
        })
    });
    let file = if candidate.is_file() || path.starts_with("board/") {
        candidate
    } else {
        ctx.web.join("index.html")
    };
    match tokio::fs::read(&file).await {
        Ok(bytes) => {
            let mime = match file.extension().and_then(|e| e.to_str()) {
                Some("html") => "text/html; charset=utf-8",
                Some("css") => "text/css; charset=utf-8",
                Some("js") => "text/javascript; charset=utf-8",
                Some("svg") => "image/svg+xml",
                Some("png") => "image/png",
                Some("json") => "application/json",
                Some("woff2") => "font/woff2",
                _ => "application/octet-stream",
            };
            (
                [
                    (header::CONTENT_TYPE, mime),
                    (header::CACHE_CONTROL, "no-cache"),
                ],
                bytes,
            )
                .into_response()
        }
        Err(_) => (StatusCode::NOT_FOUND, "not found").into_response(),
    }
}
