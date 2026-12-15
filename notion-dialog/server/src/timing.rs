//! Timing on every response, for profiling a deployment from outside:
//! `Server-Timing: app;dur=<ms>` for the time this server spent, and
//! `x-nd-started` (when the process started, so a restart shows) and
//! `x-nd-rss` (resident memory in MB, where the platform reports it).
//! The last requests are also kept, for `/_debug/timings`.
//!
//! A handler can name the stages of its work with [`stage`]; each becomes
//! its own `Server-Timing` entry. Where /proc is available, each response
//! also says how much CPU the process used and how much it read from disk
//! while the request ran (`cpu`, `disk`, `throttled`). Those count the
//! whole process, so requests running at the same time share them.

use std::cell::RefCell;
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
    stages: Vec<Stage>,
}

#[derive(Clone)]
struct Stage {
    name: &'static str,
    ms: f64,
    rows: Option<usize>,
}

tokio::task_local! {
    static STAGES: RefCell<Vec<Stage>>;
}

/// Record that `name` took from `since` until now, and how many rows it
/// handled. Outside a request this does nothing.
pub fn stage(name: &'static str, since: Instant, rows: Option<usize>) {
    let ms = since.elapsed().as_secs_f64() * 1000.0;
    let _ = STAGES.try_with(|s| s.borrow_mut().push(Stage { name, ms, rows }));
}

/// The process's CPU time, bytes read from disk and time throttled by
/// its CPU quota, where Linux reports them.
#[derive(Default, Clone, Copy)]
struct Usage {
    cpu_ms: Option<f64>,
    read_bytes: Option<u64>,
    throttled_ms: Option<f64>,
}

fn usage() -> Usage {
    // utime and stime, in clock ticks (100 per second on Linux), are the
    // 12th and 13th fields after the command name.
    let cpu_ms = std::fs::read_to_string("/proc/self/stat")
        .ok()
        .and_then(|stat| {
            let rest: Vec<&str> = stat.rsplit_once(')')?.1.split_whitespace().collect();
            let ticks: u64 =
                rest.get(11)?.parse::<u64>().ok()? + rest.get(12)?.parse::<u64>().ok()?;
            Some(ticks as f64 * 10.0)
        });
    let field = |text: &str, key: &str| {
        text.lines()
            .find_map(|l| l.strip_prefix(key))
            .and_then(|v| v.trim().parse::<u64>().ok())
    };
    let read_bytes = std::fs::read_to_string("/proc/self/io")
        .ok()
        .and_then(|io| field(&io, "read_bytes:"));
    let throttled_ms = std::fs::read_to_string("/sys/fs/cgroup/cpu.stat")
        .ok()
        .and_then(|stat| field(&stat, "throttled_usec "))
        .map(|us| us as f64 / 1000.0);
    Usage {
        cpu_ms,
        read_bytes,
        throttled_ms,
    }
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
    let mut by_stage: BTreeMap<&str, (usize, f64, f64)> = BTreeMap::new();
    for s in recent.iter() {
        let e = by.entry(&s.what).or_default();
        e.0 += 1;
        e.1 += s.ms;
        e.2 = e.2.max(s.ms);
        for st in &s.stages {
            let e = by_stage.entry(st.name).or_default();
            e.0 += 1;
            e.1 += st.ms;
            e.2 = e.2.max(st.ms);
        }
    }
    let rows = |by: &BTreeMap<&str, (usize, f64, f64)>| {
        by.iter().map(|(what, (n, sum, max))| serde_json::json!({
            "what": what, "count": n, "mean_ms": (sum / *n as f64 * 10.0).round() / 10.0, "max_ms": (max * 10.0).round() / 10.0,
        })).collect::<Vec<_>>()
    };
    let mut slowest: Vec<&Seen> = recent.iter().collect();
    slowest.sort_by(|a, b| b.ms.total_cmp(&a.ms).then(b.at.cmp(&a.at)));
    serde_json::json!({
        "started": STARTED.get(),
        "rss_mb": rss_mb(),
        "kept": recent.len(),
        "since_ms": recent.front().map(|s| s.at),
        "by_path": rows(&by),
        "by_stage": rows(&by_stage),
        "slowest": slowest.iter().take(40).map(|s| serde_json::json!({
            "at_ms": s.at, "what": s.what, "status": s.status, "ms": (s.ms * 10.0).round() / 10.0,
            "stages": s.stages.iter().map(|st| serde_json::json!({
                "name": st.name, "ms": (st.ms * 10.0).round() / 10.0, "rows": st.rows,
            })).collect::<Vec<_>>(),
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
    let before = usage();
    let (mut response, stages) = STAGES
        .scope(RefCell::new(Vec::new()), async {
            let response = next.run(request).await;
            (response, STAGES.with(|s| s.take()))
        })
        .await;
    let ms = at.elapsed().as_secs_f64() * 1000.0;
    let after = usage();
    let mut timing = vec![format!("app;dur={ms:.1}")];
    for st in &stages {
        timing.push(match st.rows {
            Some(rows) => format!("{};dur={:.1};desc=\"{rows} rows\"", st.name, st.ms),
            None => format!("{};dur={:.1}", st.name, st.ms),
        });
    }
    if let (Some(a), Some(b)) = (before.cpu_ms, after.cpu_ms) {
        timing.push(format!("cpu;dur={:.0}", b - a));
    }
    if let (Some(a), Some(b)) = (before.read_bytes, after.read_bytes) {
        timing.push(format!(
            "disk;desc=\"{} KB read\"",
            b.saturating_sub(a) / 1024
        ));
    }
    if let (Some(a), Some(b)) = (before.throttled_ms, after.throttled_ms) {
        timing.push(format!("throttled;dur={:.1}", b - a));
    }
    remember(Seen {
        at: wall,
        what,
        status: response.status().as_u16(),
        ms,
        stages,
    });
    let headers = response.headers_mut();
    if let Ok(v) = HeaderValue::from_str(&timing.join(", ")) {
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
            .route(
                "/staged",
                get(|| async {
                    stage("step", Instant::now(), Some(3));
                    "done"
                }),
            )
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
        let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
        stream
            .write_all(b"GET /staged HTTP/1.1\r\nhost: x\r\nconnection: close\r\n\r\n")
            .await
            .unwrap();
        let mut reply = String::new();
        stream.read_to_string(&mut reply).await.unwrap();
        assert!(reply.contains("step;dur="), "{reply}");
        assert!(reply.contains("desc=\"3 rows\""), "{reply}");
        if std::path::Path::new("/proc/self/stat").exists() {
            assert!(reply.contains("cpu;dur="), "{reply}");
            assert!(reply.contains(" KB read"), "{reply}");
        }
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
