//! Timing on every response, for profiling a deployment from outside:
//! `Server-Timing: app;dur=<ms>` for the time this server spent, and
//! `x-nd-started` (when the process started, so a restart shows) and
//! `x-nd-rss` (resident memory in MB, where the platform reports it).
//! The last requests are also kept, for `/_debug/timings`.

use std::collections::{BTreeMap, VecDeque};
use std::sync::{Mutex, OnceLock};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use axum::extract::Request;
use axum::http::HeaderValue;
use axum::middleware::Next;
use axum::response::Response;

static STARTED: OnceLock<u64> = OnceLock::new();

/// How many recent requests are kept.
const KEPT: usize = 1000;

struct Seen {
    at: u64,
    what: String,
    status: u16,
    ms: f64,
}

static RECENT: Mutex<VecDeque<Seen>> = Mutex::new(VecDeque::new());

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn remember(seen: Seen) {
    let mut recent = RECENT.lock().unwrap_or_else(|e| e.into_inner());
    if recent.len() == KEPT {
        recent.pop_front();
    }
    recent.push_back(seen);
}

/// The kept requests: per method and path, how many, their mean and
/// slowest; and the slowest single requests, newest first among equals.
pub fn summary() -> serde_json::Value {
    let recent = RECENT.lock().unwrap_or_else(|e| e.into_inner());
    let mut by: BTreeMap<&str, (usize, f64, f64)> = BTreeMap::new();
    for s in recent.iter() {
        let e = by.entry(&s.what).or_default();
        e.0 += 1;
        e.1 += s.ms;
        e.2 = e.2.max(s.ms);
    }
    let mut slowest: Vec<&Seen> = recent.iter().collect();
    slowest.sort_by(|a, b| b.ms.total_cmp(&a.ms).then(b.at.cmp(&a.at)));
    serde_json::json!({
        "started": STARTED.get(),
        "rss_mb": rss_mb(),
        "kept": recent.len(),
        "since_ms": recent.front().map(|s| s.at),
        "by_path": by.iter().map(|(what, (n, sum, max))| serde_json::json!({
            "what": what, "count": n, "mean_ms": (sum / *n as f64 * 10.0).round() / 10.0, "max_ms": (max * 10.0).round() / 10.0,
        })).collect::<Vec<_>>(),
        "slowest": slowest.iter().take(40).map(|s| serde_json::json!({
            "at_ms": s.at, "what": s.what, "status": s.status, "ms": (s.ms * 10.0).round() / 10.0,
        })).collect::<Vec<_>>(),
    })
}

/// Remember when the process started; call once at startup.
pub fn start() {
    STARTED.get_or_init(|| {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0)
    });
}

/// Resident memory in MB, from /proc on Linux; None elsewhere.
fn rss_mb() -> Option<u64> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    let line = status.lines().find(|l| l.starts_with("VmRSS:"))?;
    let kb: u64 = line.split_whitespace().nth(1)?.parse().ok()?;
    Some(kb / 1024)
}

pub async fn layer(request: Request, next: Next) -> Response {
    let at = Instant::now();
    let wall = now_ms();
    // Paths only: page ids are fine, query strings are left out.
    let what = format!("{} {}", request.method(), request.uri().path());
    let mut response = next.run(request).await;
    let ms = at.elapsed().as_secs_f64() * 1000.0;
    remember(Seen {
        at: wall,
        what,
        status: response.status().as_u16(),
        ms,
    });
    let headers = response.headers_mut();
    if let Ok(v) = HeaderValue::from_str(&format!("app;dur={ms:.1}")) {
        headers.append("server-timing", v);
    }
    if let Some(started) = STARTED.get() {
        headers.insert("x-nd-started", HeaderValue::from(*started));
    }
    if let Some(rss) = rss_mb() {
        headers.insert("x-nd-rss", HeaderValue::from(rss));
    }
    response
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::Router;
    use axum::routing::get;
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

    #[tokio::test]
    async fn it_times_every_response_and_says_when_the_server_started() {
        start();
        let app = Router::new()
            .route("/", get(|| async { "hi" }))
            .layer(axum::middleware::from_fn(layer));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
        stream
            .write_all(b"GET / HTTP/1.1\r\nhost: x\r\nconnection: close\r\n\r\n")
            .await
            .unwrap();
        let mut reply = String::new();
        stream.read_to_string(&mut reply).await.unwrap();
        let reply = reply.to_lowercase();
        assert!(reply.contains("server-timing: app;dur="), "{reply}");
        assert!(reply.contains("x-nd-started: "), "{reply}");
        let summary = summary();
        assert!(
            summary["by_path"]
                .as_array()
                .unwrap()
                .iter()
                .any(|p| p["what"] == "GET /"),
            "{summary}"
        );
    }
}
