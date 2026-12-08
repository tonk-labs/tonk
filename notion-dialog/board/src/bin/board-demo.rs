//! A board on its own, in memory, for working on the board without the
//! workspace: `cargo run -p notion-board --features demo -- [--port 4190]`.
//!
//! It answers the commands a host exposes (`get_board`, `add_to_board`,
//! `update_board`) at `/api/<command>`, pushes every change to `/api/events`,
//! and stands in for the corpus with a few cards at `/api/card`.

use std::{
    net::SocketAddr,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::{StatusCode, header},
    response::{
        IntoResponse, Response,
        sse::{Event, KeepAlive, Sse},
    },
    routing::{get, post},
};
use notion_board::{Change, Item, add, update};
use serde_json::{Value, json};
use tokio::sync::{Mutex, broadcast};

#[derive(Clone)]
struct Demo {
    items: Arc<Mutex<Vec<Item>>>,
    events: broadcast::Sender<String>,
    next: Arc<AtomicU64>,
    web: PathBuf,
}

const CARDS: &[(&str, &str, &str, &str)] = &[
    (
        "bug-134",
        "🐞",
        "Passkeys don't work inside the in-app browser!",
        "BUG-134 · Triage · Low",
    ),
    (
        "bug-146",
        "🐞",
        "\"Add a passkey\" before activation fails silently and leaves an orphan credential",
        "BUG-146 · In progress · Medium",
    ),
    (
        "bug-344",
        "🐞",
        "Sign in with a recovery key instead of a passkey",
        "BUG-344 · Todo · High",
    ),
    (
        "doc-matrix",
        "📄",
        "Tonk feature matrix",
        "Vault · Reference",
    ),
];

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().collect();
    let port = args
        .iter()
        .position(|a| a == "--port")
        .and_then(|i| args.get(i + 1))
        .and_then(|p| p.parse().ok())
        .unwrap_or(4190u16);
    let web = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("web");
    let demo = Demo {
        items: Arc::default(),
        events: broadcast::channel(256).0,
        next: Arc::new(AtomicU64::new(1)),
        web,
    };
    let app =
        Router::new()
            .route(
                "/",
                get(|State(d): State<Demo>| async move { file(&d, "demo.html").await }),
            )
            .route(
                "/web/{name}",
                get(
                    |State(d): State<Demo>, Path(name): Path<String>| async move {
                        file(&d, &name).await
                    },
                ),
            )
            .route("/api/card", get(card))
            .route("/api/events", get(events))
            .route("/api/{command}", post(command))
            .with_state(demo);
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    println!("board-demo at http://{addr}");
    axum::serve(tokio::net::TcpListener::bind(addr).await?, app).await?;
    Ok(())
}

async fn file(demo: &Demo, name: &str) -> Response {
    if name.contains("..") || name.contains('/') {
        return StatusCode::NOT_FOUND.into_response();
    }
    let kind = match name.rsplit('.').next() {
        Some("html") => "text/html; charset=utf-8",
        Some("js") => "text/javascript",
        Some("css") => "text/css",
        _ => "application/octet-stream",
    };
    match tokio::fs::read(demo.web.join(name)).await {
        Ok(bytes) => (
            [
                (header::CONTENT_TYPE, kind),
                (header::CACHE_CONTROL, "no-store"),
            ],
            bytes,
        )
            .into_response(),
        Err(_) => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn card(Query(q): Query<std::collections::HashMap<String, String>>) -> Response {
    let id = q.get("id").cloned().unwrap_or_default();
    match CARDS.iter().find(|(cid, ..)| *cid == id) {
        Some((id, icon, title, meta)) => {
            Json(json!({ "id": id, "icon": icon, "title": title, "meta": meta })).into_response()
        }
        None => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": format!("no page {id}") })),
        )
            .into_response(),
    }
}

async fn events(
    State(demo): State<Demo>,
) -> Sse<impl futures_util::Stream<Item = Result<Event, std::convert::Infallible>>> {
    let rx = demo.events.subscribe();
    let stream = futures_util::stream::unfold(rx, |mut rx| async move {
        match rx.recv().await {
            Ok(msg) => Some((Ok(Event::default().data(msg)), rx)),
            // Missed changes: the client reloads the board.
            Err(broadcast::error::RecvError::Lagged(_)) => {
                Some((Ok(Event::default().data("{\"resync\":true}")), rx))
            }
            Err(broadcast::error::RecvError::Closed) => None,
        }
    });
    Sse::new(stream).keep_alive(KeepAlive::default())
}

async fn command(
    State(demo): State<Demo>,
    Path(command): Path<String>,
    Json(args): Json<Value>,
) -> Response {
    let mut items = demo.items.lock().await;
    let result = match command.as_str() {
        "get_board" => Ok((Vec::new(), json!({ "items": *items }))),
        "add_to_board" => add(&items, &args, Some("demo"), || {
            format!("i{}", demo.next.fetch_add(1, Ordering::Relaxed))
        })
        .map(|(changes, created)| (changes, json!({ "created": created }))),
        "update_board" => update(&items, &args).map(|changes| (changes, json!({ "ok": true }))),
        _ => {
            return (
                StatusCode::NOT_FOUND,
                Json(json!({ "error": format!("unknown command {command}") })),
            )
                .into_response();
        }
    };
    match result {
        Ok((changes, answer)) => {
            let mut put = Vec::new();
            let mut removed = Vec::new();
            for change in changes {
                match change {
                    Change::Put(item) => {
                        let item = *item;
                        match items.iter_mut().find(|i| i.id == item.id) {
                            Some(slot) => *slot = item.clone(),
                            None => items.push(item.clone()),
                        }
                        put.push(item);
                    }
                    Change::Remove(id) => {
                        items.retain(|i| i.id != id);
                        removed.push(id);
                    }
                }
            }
            if !put.is_empty() || !removed.is_empty() {
                let _ = demo
                    .events
                    .send(json!({ "put": put, "remove": removed }).to_string());
            }
            Json(json!({ "result": answer })).into_response()
        }
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": e.to_string() })),
        )
            .into_response(),
    }
}
