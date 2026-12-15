mod auth;
mod commands;
mod compact;
mod filter;
mod formula;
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
mod timing;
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

use crate::auth::Auth;
use crate::model::App;
use crate::model::members::{Kind, Member};

#[derive(Clone)]
struct Ctx {
    app: Arc<App>,
    auth: Arc<Auth>,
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
                     \x20             [--public-url URL] [--listen ADDR]\n\
                     notion-dialog compact FROM TO\n\n\
                     A Notion-style workspace stored in a dialog-db repository at DIR.\n\
                     Web UI at http://127.0.0.1:PORT, MCP at http://127.0.0.1:PORT/mcp.\n\
                     Everyone signs in with the team link, PUBLIC_URL/join#CODE, giving\n\
                     their name; any member can also send a one-time invite link.\n\
                     CODE is NOTION_DIALOG_TEAM_CODE when set (then never printed),\n\
                     otherwise a new one each start, printed below.\n\
                     --public-url is the address members use (for a tunnel or proxy).\n\
                     --listen is the address to serve on (127.0.0.1; 0.0.0.0 in a container).\n\
                     compact writes the workspace at FROM into the new directory TO as\n\
                     its current state alone, without its history."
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
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("compact") {
        let [_, from, to] = args.as_slice() else {
            anyhow::bail!("usage: notion-dialog compact FROM TO");
        };
        let started = std::time::Instant::now();
        let summary = compact::compact(from, to).await?;
        println!(
            "compacted {from} into {to}: {} entities, {} facts, {} commits, {:.1}s",
            summary.entities,
            summary.facts,
            summary.commits,
            started.elapsed().as_secs_f64()
        );
        return Ok(());
    }
    timing::start();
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
    let auth = Arc::new(Auth::open(&opts.data)?);
    let local = format!("http://127.0.0.1:{}", opts.port);
    let public = opts.public.clone().unwrap_or(local);
    let ctx = Ctx {
        app,
        auth,
        mirror,
        web: opts.web,
        public,
    };
    match std::env::var("NOTION_DIALOG_TEAM_CODE") {
        Ok(code) if !code.is_empty() => {
            ctx.auth.set_team_code(&code)?;
            println!("  team link: {}/join#<NOTION_DIALOG_TEAM_CODE>", ctx.public);
        }
        _ => {
            let code = auth::secret();
            ctx.auth.set_team_code(&code)?;
            println!("  team link: {}/join#{code}", ctx.public);
        }
    }
    let router = Router::new()
        .route("/auth/me", get(auth_me))
        .route("/auth/join", post(auth_join))
        .route("/auth/signout", post(auth_signout))
        .route("/auth/invite", post(auth_invite))
        .route("/auth/agent", post(auth_agent))
        .route("/auth/remove", post(auth_remove))
        .route("/api/commands", get(list_commands))
        .route("/api/events", get(events))
        .route("/api/{command}", post(api))
        .route("/_mirror/{op}", post(mirror_route))
        .route("/_debug/timings", get(debug_timings))
        .route("/mcp", post(mcp_post).get(mcp_get).delete(mcp_get))
        .fallback(get(static_file))
        .layer(axum::middleware::from_fn(timing::layer))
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
fn same_origin(ctx: &Ctx, headers: &HeaderMap) -> bool {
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

fn json_response(status: StatusCode, body: Json) -> Response {
    (
        status,
        [(header::CONTENT_TYPE, "application/json")],
        body.to_string(),
    )
        .into_response()
}

const COOKIE: &str = "nd_token";

/// The token a request carries: a bearer header (agents) or the cookie
/// (browsers).
fn token(headers: &HeaderMap) -> Option<String> {
    if let Some(bearer) = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
    {
        return Some(bearer.trim().to_string());
    }
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .find_map(|pair| pair.trim().strip_prefix("nd_token=").map(str::to_string))
}

/// The current member a request comes from, and its token.
async fn signed_in(ctx: &Ctx, headers: &HeaderMap) -> Option<(Member, String)> {
    let token = token(headers)?;
    let id = ctx.auth.member_for(&token).await?;
    let member = ctx.app.member(&id).await.ok()??;
    Some((member, token))
}

fn unauthorized() -> Response {
    json_response(
        StatusCode::UNAUTHORIZED,
        json!({ "error": "sign in with an invite link from a member of this workspace" }),
    )
}

/// The signed-in person a member-management request comes from.
async fn person(ctx: &Ctx, headers: &HeaderMap) -> Result<Member, Box<Response>> {
    if !same_origin(ctx, headers) {
        return Err(Box::new(json_response(
            StatusCode::FORBIDDEN,
            json!({ "error": "cross-origin request refused" }),
        )));
    }
    match signed_in(ctx, headers).await {
        Some((m, _)) if m.kind == Kind::Person => Ok(m),
        Some(_) => Err(Box::new(json_response(
            StatusCode::FORBIDDEN,
            json!({ "error": "only people manage members" }),
        ))),
        None => Err(Box::new(unauthorized())),
    }
}

fn member_json(m: &Member) -> Json {
    json!({ "id": m.id, "name": m.name, "kind": m.kind.as_str() })
}

fn body_json(body: &Bytes) -> Json {
    serde_json::from_slice(body).unwrap_or_else(|_| json!({}))
}

fn arg<'a>(body: &'a Json, key: &str) -> &'a str {
    body.get(key).and_then(Json::as_str).unwrap_or("").trim()
}

fn cookie(ctx: &Ctx, value: &str, max_age: u64) -> String {
    let secure = if ctx.public.starts_with("https://") {
        "; Secure"
    } else {
        ""
    };
    format!("{COOKIE}={value}; Path=/; HttpOnly; SameSite=Lax; Max-Age={max_age}{secure}")
}

async fn auth_me(State(ctx): State<Ctx>, headers: HeaderMap) -> Response {
    match signed_in(&ctx, &headers).await {
        Some((m, _)) => json_response(StatusCode::OK, json!({ "member": member_json(&m) })),
        None => unauthorized(),
    }
}

/// Spend an invite code for a cookie. The code travels in the link's
/// fragment, so it reaches only this request, not server or proxy logs.
async fn auth_join(State(ctx): State<Ctx>, headers: HeaderMap, body: Bytes) -> Response {
    if !same_origin(&ctx, &headers) {
        return json_response(
            StatusCode::FORBIDDEN,
            json!({ "error": "cross-origin request refused" }),
        );
    }
    let body = body_json(&body);
    let code = arg(&body, "code");
    if ctx.auth.is_team_code(code) && arg(&body, "name").trim().is_empty() {
        return json_response(
            StatusCode::BAD_REQUEST,
            json!({ "error": "enter your name", "name_required": true }),
        );
    }
    let result = async {
        let member = if ctx.auth.is_team_code(code) {
            // The team link signs in the person with this name, or adds them.
            let name = arg(&body, "name").trim();
            let found = ctx
                .app
                .people()
                .await?
                .into_iter()
                .find(|m| m.name.eq_ignore_ascii_case(name));
            match found {
                Some(m) => m,
                None => {
                    model::ORIGIN
                        .scope("web".into(), ctx.app.add_member(name, Kind::Person, None))
                        .await?
                }
            }
        } else {
            let Some(id) = ctx.auth.redeem(code).await? else {
                return Ok::<_, anyhow::Error>(None);
            };
            let Some(member) = ctx.app.member(&id).await? else {
                return Ok(None);
            };
            member
        };
        let token = ctx.auth.issue_token(&member.id).await?;
        Ok(Some((member, token)))
    }
    .await;
    match result {
        Ok(Some((member, token))) => (
            StatusCode::OK,
            [
                (header::CONTENT_TYPE, "application/json".to_string()),
                (header::SET_COOKIE, cookie(&ctx, &token, 60 * 60 * 24 * 365)),
            ],
            json!({ "member": member_json(&member) }).to_string(),
        )
            .into_response(),
        Ok(None) => json_response(
            StatusCode::BAD_REQUEST,
            json!({ "error": "this invite link has been used or has expired; ask for a new one" }),
        ),
        Err(e) => json_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            json!({ "error": format!("{e:#}") }),
        ),
    }
}

async fn auth_signout(State(ctx): State<Ctx>, headers: HeaderMap) -> Response {
    if let Some(token) = token(&headers) {
        let _ = ctx.auth.revoke_token(&token).await;
    }
    (
        StatusCode::OK,
        [(header::SET_COOKIE, cookie(&ctx, "", 0))],
        "",
    )
        .into_response()
}

/// Invite a person (`name`), or make a new sign-in link for an existing
/// person (`member`).
async fn auth_invite(State(ctx): State<Ctx>, headers: HeaderMap, body: Bytes) -> Response {
    let me = match person(&ctx, &headers).await {
        Ok(m) => m,
        Err(r) => return *r,
    };
    let body = body_json(&body);
    let result = model::ORIGIN
        .scope(
            "web".into(),
            crate::store::AUTHOR.scope(me.id.clone(), async {
                let member = match arg(&body, "member") {
                    "" => {
                        ctx.app
                            .add_member(arg(&body, "name"), Kind::Person, None)
                            .await?
                    }
                    id => match ctx.app.member(id).await? {
                        Some(m) if m.kind == Kind::Person => m,
                        _ => anyhow::bail!("no such person"),
                    },
                };
                let code = ctx.auth.issue_invite(&member.id).await?;
                Ok::<_, anyhow::Error>(json!({
                    "member": member_json(&member),
                    "link": format!("{}/join#{code}", ctx.public),
                }))
            }),
        )
        .await;
    match result {
        Ok(v) => json_response(StatusCode::OK, v),
        Err(e) => json_response(
            StatusCode::BAD_REQUEST,
            json!({ "error": format!("{e:#}") }),
        ),
    }
}

/// Connect an agent owned by the signed-in person: a member of its own,
/// with a token for its MCP client.
async fn auth_agent(State(ctx): State<Ctx>, headers: HeaderMap, body: Bytes) -> Response {
    let me = match person(&ctx, &headers).await {
        Ok(m) => m,
        Err(r) => return *r,
    };
    let body = body_json(&body);
    let result = model::ORIGIN
        .scope("web".into(), crate::store::AUTHOR.scope(me.id.clone(), async {
            let member = ctx
                .app
                .add_member(arg(&body, "name"), Kind::Agent, Some(&me.id))
                .await?;
            let token = ctx.auth.issue_token(&member.id).await?;
            let server: String = member
                .name
                .to_lowercase()
                .chars()
                .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
                .collect();
            let command = format!(
                "claude mcp add --transport http {} {}/mcp --header \"Authorization: Bearer {token}\"",
                server.trim_matches('-'),
                ctx.public
            );
            Ok::<_, anyhow::Error>(json!({
                "member": member_json(&member),
                "url": format!("{}/mcp", ctx.public),
                "token": token,
                "command": command,
            }))
        }))
        .await;
    match result {
        Ok(v) => json_response(StatusCode::OK, v),
        Err(e) => json_response(
            StatusCode::BAD_REQUEST,
            json!({ "error": format!("{e:#}") }),
        ),
    }
}

async fn auth_remove(State(ctx): State<Ctx>, headers: HeaderMap, body: Bytes) -> Response {
    let me = match person(&ctx, &headers).await {
        Ok(m) => m,
        Err(r) => return *r,
    };
    let body = body_json(&body);
    let id = arg(&body, "member").to_string();
    if id == me.id {
        return json_response(
            StatusCode::BAD_REQUEST,
            json!({ "error": "you cannot remove yourself" }),
        );
    }
    let result = model::ORIGIN
        .scope(
            "web".into(),
            crate::store::AUTHOR.scope(me.id.clone(), async {
                ctx.app.remove_member(&id).await?;
                ctx.auth.revoke_member(&id).await
            }),
        )
        .await;
    match result {
        Ok(()) => json_response(StatusCode::OK, json!({ "removed": id })),
        Err(e) => json_response(
            StatusCode::BAD_REQUEST,
            json!({ "error": format!("{e:#}") }),
        ),
    }
}

/// The recent requests' timings (see `timing`), for a caller holding the
/// team code as a bearer token.
async fn debug_timings(State(ctx): State<Ctx>, headers: HeaderMap) -> Response {
    let code = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .unwrap_or("");
    if code.is_empty() || !ctx.auth.is_team_code(code) {
        return (StatusCode::NOT_FOUND, "not found").into_response();
    }
    axum::Json(timing::summary()).into_response()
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
    let Some((me, _)) = signed_in(&ctx, &headers).await else {
        return unauthorized();
    };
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
            crate::store::AUTHOR.scope(me.id, commands::run(&ctx.app, &command, args)),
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
    if signed_in(&ctx, &headers).await.is_none() {
        return unauthorized();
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
    let Some((me, _)) = signed_in(&ctx, &headers).await else {
        return unauthorized();
    };
    crate::store::AUTHOR
        .scope(me.id, mcp_messages(ctx, body))
        .await
}

async fn mcp_messages(ctx: Ctx, body: Bytes) -> Response {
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
            if let Some(r) = mcp::handle(&ctx.app, item).await {
                out.push(r);
            }
        }
        if out.is_empty() {
            return StatusCode::ACCEPTED.into_response();
        }
        return json_response(StatusCode::OK, json!(out));
    }
    match mcp::handle(&ctx.app, message).await {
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
