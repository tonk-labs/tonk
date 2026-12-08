mod commands;
mod filter;
mod formula;
mod markdown;
mod mcp;
mod model;
mod order;
mod schema;
mod seed;
mod store;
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

use crate::model::App;

#[derive(Clone)]
struct Ctx {
    app: Arc<App>,
    web: PathBuf,
}

struct Options {
    data: String,
    port: u16,
    web: PathBuf,
    seed: bool,
}

fn options() -> Options {
    let mut opts = Options {
        data: "data".into(),
        port: 4100,
        web: PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../web"),
        seed: true,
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
            "-h" | "--help" => {
                println!(
                    "notion-dialog [--data DIR] [--port 4100] [--web DIR] [--no-seed]\n\n\
                     A Notion-style workspace stored in a dialog-db repository at DIR.\n\
                     Web UI at http://127.0.0.1:PORT, MCP at http://127.0.0.1:PORT/mcp."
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
    let store = store::Store::open(&opts.data).await?;
    let app = Arc::new(App::new(store));
    if opts.seed {
        seed::seed_if_empty(&app).await?;
    }
    let ctx = Ctx { app, web: opts.web };
    let router = Router::new()
        .route("/api/commands", get(list_commands))
        .route("/api/events", get(events))
        .route("/api/{command}", post(api))
        .route("/mcp", post(mcp_post).get(mcp_get).delete(mcp_get))
        .fallback(get(static_file))
        .with_state(ctx);
    let addr = format!("127.0.0.1:{}", opts.port);
    let listener = tokio::net::TcpListener::bind(&addr).await?;
    println!("notion-dialog: data in {}", opts.data);
    println!("  web  http://{addr}");
    println!("  mcp  http://{addr}/mcp");
    axum::serve(listener, router).await?;
    Ok(())
}

/// Refuse browser requests from other sites (DNS rebinding, CSRF):
/// a request carrying an Origin must come from this server.
fn same_origin(headers: &HeaderMap) -> bool {
    match headers.get(header::ORIGIN).and_then(|o| o.to_str().ok()) {
        None => true,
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
    if !same_origin(&headers) {
        return json_response(
            StatusCode::FORBIDDEN,
            json!({ "error": "cross-origin request refused" }),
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
    match model::ORIGIN
        .scope(origin, commands::run(&ctx.app, &command, args))
        .await
    {
        Ok(result) => json_response(StatusCode::OK, json!({ "result": result })),
        Err(e) => json_response(
            StatusCode::BAD_REQUEST,
            json!({ "error": format!("{e:#}") }),
        ),
    }
}

async fn events(
    State(ctx): State<Ctx>,
) -> Sse<impl Stream<Item = Result<Event, std::convert::Infallible>>> {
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
    if !same_origin(&headers) {
        return json_response(
            StatusCode::FORBIDDEN,
            json!({ "error": "cross-origin request refused" }),
        );
    }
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
    let candidate = ctx.web.join(if path.is_empty() || !safe {
        "index.html"
    } else {
        path
    });
    let file = if candidate.is_file() {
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
