//! Timing on every response, for profiling a deployment from outside:
//! `Server-Timing: app;dur=<ms>` for the time this server spent, and
//! `x-nd-started` (when the process started, so a restart shows) and
//! `x-nd-rss` (resident memory in MB, where the platform reports it).

use std::sync::OnceLock;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use axum::extract::Request;
use axum::http::HeaderValue;
use axum::middleware::Next;
use axum::response::Response;

static STARTED: OnceLock<u64> = OnceLock::new();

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
    let mut response = next.run(request).await;
    let ms = at.elapsed().as_secs_f64() * 1000.0;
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
    }
}
