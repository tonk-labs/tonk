//! Keeping the data directory somewhere that outlives the server.
//!
//! In a container whose disk goes when it stops, a keeper outside (the
//! preview's Durable Object) holds a copy of the data directory: the
//! repository, the workspace key and `access.json`. It pulls changes after
//! requests and pushes everything back into a fresh container before the
//! server opens the repository.
//!
//! The repository's `archive` and `blob` directories hold files named by
//! their content, never rewritten, so each is sent once; everything else
//! (branch heads, keys, access state) is small and sent whole each time.
//! A snapshot reads those under the store's write lock, so the heads it
//! sends never name blocks the keeper does not have. A content file is
//! sent only once it is two seconds old, so one still being written waits
//! for the next snapshot.
//!
//! Every route needs the key the keeper started the server with
//! (`NOTION_DIALOG_MIRROR_KEY`), in the `x-mirror-key` header.

use std::collections::{HashMap, HashSet};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use anyhow::{Context, Result, anyhow, bail, ensure};
use axum::Router;
use axum::body::Bytes;
use axum::extract::{Path as RoutePath, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use serde_json::{Value as Json, json};
use tokio::sync::{Mutex, oneshot};

/// How old a content file must be before a snapshot sends it.
const SETTLED: Duration = Duration::from_secs(2);

pub struct Mirror {
    dir: PathBuf,
    key: String,
    /// Content files the keeper has confirmed it holds.
    acked: Mutex<HashSet<String>>,
    /// Content files each unconfirmed snapshot sent.
    sent: Mutex<HashMap<String, Vec<String>>>,
}

/// Whether `path` (relative, `/`-separated) is a file named by its
/// content.
fn immutable(path: &str) -> bool {
    path.split('/').any(|seg| seg == "archive" || seg == "blob")
}

/// The file `path` names inside `dir`, refusing anything that would leave
/// it.
fn inside(dir: &Path, path: &str) -> Result<PathBuf> {
    let rel = Path::new(path);
    ensure!(
        !path.is_empty() && rel.components().all(|c| matches!(c, Component::Normal(_))),
        "a mirrored path must be relative and plain: {path}"
    );
    Ok(dir.join(rel))
}

/// Every file under `dir` but temporaries, by relative path.
fn walk(dir: &Path) -> Result<Vec<(String, std::fs::Metadata)>> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(at) = stack.pop() {
        let entries = match std::fs::read_dir(&at) {
            Ok(e) => e,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e).with_context(|| format!("reading {}", at.display())),
        };
        for entry in entries {
            let entry = entry?;
            let meta = entry.metadata()?;
            let path = entry.path();
            if meta.is_dir() {
                stack.push(path);
                continue;
            }
            if path.extension().is_some_and(|e| e == "tmp") {
                continue;
            }
            let rel = path
                .strip_prefix(dir)?
                .components()
                .map(|c| c.as_os_str().to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join("/");
            out.push((rel, meta));
        }
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(out)
}

/// Files framed as `u32 path length, path, u64 length, bytes`, repeated,
/// all big-endian.
pub fn frame(files: &[(String, Vec<u8>)]) -> Vec<u8> {
    let mut out = Vec::new();
    for (path, bytes) in files {
        out.extend((path.len() as u32).to_be_bytes());
        out.extend(path.as_bytes());
        out.extend((bytes.len() as u64).to_be_bytes());
        out.extend(bytes);
    }
    out
}

pub fn unframe(mut bytes: &[u8]) -> Result<Vec<(String, Vec<u8>)>> {
    let mut out = Vec::new();
    let take = |n: usize, bytes: &mut &[u8]| -> Result<Vec<u8>> {
        ensure!(bytes.len() >= n, "a truncated frame");
        let (head, rest) = bytes.split_at(n);
        *bytes = rest;
        Ok(head.to_vec())
    };
    while !bytes.is_empty() {
        let n = u32::from_be_bytes(take(4, &mut bytes)?.try_into().expect("4")) as usize;
        let path = String::from_utf8(take(n, &mut bytes)?).context("a path is UTF-8")?;
        let n = u64::from_be_bytes(take(8, &mut bytes)?.try_into().expect("8")) as usize;
        out.push((path, take(n, &mut bytes)?));
    }
    Ok(out)
}

fn write_file(dir: &Path, path: &str, bytes: &[u8]) -> Result<()> {
    let target = inside(dir, path)?;
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = target.with_extension("mirror.tmp");
    std::fs::write(&tmp, bytes)?;
    #[cfg(unix)]
    if !immutable(path) {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600))?;
    }
    std::fs::rename(&tmp, &target)?;
    Ok(())
}

fn keyed(key: &str, headers: &HeaderMap) -> bool {
    let given = headers
        .get("x-mirror-key")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    // Compare digests, so the comparison takes the same time whatever
    // prefix matches.
    !key.is_empty()
        && dialog_common::Blake3Hash::hash(given.as_bytes())
            == dialog_common::Blake3Hash::hash(key.as_bytes())
}

fn reply(result: Result<Json>) -> Response {
    match result {
        Ok(v) => (StatusCode::OK, axum::Json(v)).into_response(),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            axum::Json(json!({ "error": format!("{e:#}") })),
        )
            .into_response(),
    }
}

/// Before the server opens anything: serve only the keeper, which writes
/// back the files it holds and then says it is done. The content files
/// restored, which the keeper need not be sent again.
pub async fn restore(addr: &str, dir: &str, key: &str) -> Result<HashSet<String>> {
    struct Restoring {
        dir: PathBuf,
        key: String,
        restored: Mutex<HashSet<String>>,
        done: Mutex<Option<oneshot::Sender<()>>>,
    }
    std::fs::create_dir_all(dir)?;
    let (tx, rx) = oneshot::channel();
    let state = Arc::new(Restoring {
        dir: PathBuf::from(dir),
        key: key.to_string(),
        restored: Mutex::new(HashSet::new()),
        done: Mutex::new(Some(tx)),
    });
    async fn route(
        State(state): State<Arc<Restoring>>,
        RoutePath(op): RoutePath<String>,
        headers: HeaderMap,
        body: Bytes,
    ) -> Response {
        if !keyed(&state.key, &headers) {
            return StatusCode::FORBIDDEN.into_response();
        }
        reply(
            async {
                match op.as_str() {
                    "state" => Ok(json!({ "phase": "restore" })),
                    "restore" => {
                        let files = unframe(&body)?;
                        let mut restored = state.restored.lock().await;
                        for (path, bytes) in &files {
                            write_file(&state.dir, path, bytes)?;
                            if immutable(path) {
                                restored.insert(path.clone());
                            }
                        }
                        Ok(json!({ "written": files.len() }))
                    }
                    "done" => {
                        if let Some(tx) = state.done.lock().await.take() {
                            let _ = tx.send(());
                        }
                        Ok(json!({ "phase": "starting" }))
                    }
                    _ => bail!("no mirror operation {op}"),
                }
            }
            .await,
        )
    }
    let router = Router::new()
        .route("/_mirror/{op}", post(route).get(route))
        .fallback(get(|| async {
            (
                StatusCode::SERVICE_UNAVAILABLE,
                "starting: restoring the workspace",
            )
        }))
        .with_state(state.clone());
    let listener = tokio::net::TcpListener::bind(addr).await?;
    println!("notion-dialog: waiting for the workspace to be restored");
    axum::serve(listener, router)
        .with_graceful_shutdown(async {
            let _ = rx.await;
        })
        .await?;
    let restored = std::mem::take(&mut *state.restored.lock().await);
    println!("notion-dialog: restored {} content files", restored.len());
    Ok(restored)
}

impl Mirror {
    pub fn new(dir: &str, key: String, restored: HashSet<String>) -> Self {
        Self {
            dir: PathBuf::from(dir),
            key,
            acked: Mutex::new(restored),
            sent: Mutex::new(HashMap::new()),
        }
    }

    pub fn allowed(&self, headers: &HeaderMap) -> bool {
        keyed(&self.key, headers)
    }

    /// The small files whole, and the settled content files the keeper
    /// lacks, by name. Call holding the store's write lock.
    pub async fn snapshot(&self) -> Result<Json> {
        let acked = self.acked.lock().await;
        let now = SystemTime::now();
        let mut mutable = serde_json::Map::new();
        let mut content = Vec::new();
        for (path, meta) in walk(&self.dir)? {
            if immutable(&path) {
                let settled = meta
                    .modified()
                    .ok()
                    .and_then(|m| now.duration_since(m).ok())
                    .is_some_and(|age| age >= SETTLED);
                if settled && !acked.contains(&path) {
                    content.push(path);
                }
            } else {
                let bytes = std::fs::read(self.dir.join(&path))?;
                mutable.insert(path, json!(base64url(&bytes)));
            }
        }
        drop(acked);
        let id = crate::model::new_id();
        self.sent.lock().await.insert(id.clone(), content.clone());
        Ok(json!({ "id": id, "mutable": mutable, "content": content }))
    }

    /// The content files `paths` names, framed.
    pub fn files(&self, paths: &[String]) -> Result<Vec<u8>> {
        let mut out = Vec::new();
        for path in paths {
            ensure!(immutable(path), "only content files are fetched by name");
            let bytes = std::fs::read(inside(&self.dir, path)?)
                .with_context(|| format!("reading {path}"))?;
            out.push((path.clone(), bytes));
        }
        Ok(frame(&out))
    }

    /// The keeper holds everything snapshot `id` sent.
    pub async fn ack(&self, id: &str) -> Result<usize> {
        let paths = self
            .sent
            .lock()
            .await
            .remove(id)
            .ok_or_else(|| anyhow!("no snapshot {id}"))?;
        let n = paths.len();
        self.acked.lock().await.extend(paths);
        Ok(n)
    }
}

/// Unpadded base64url, as the keeper decodes it.
fn base64url(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let n = chunk
            .iter()
            .enumerate()
            .fold(0u32, |n, (i, b)| n | (*b as u32) << (16 - 8 * i));
        for i in 0..=chunk.len() {
            out.push(ALPHABET[(n >> (18 - 6 * i) & 63) as usize] as char);
        }
    }
    out
}

#[cfg(test)]
mod tests {

    #[test]
    fn it_encodes_unpadded_base64url() {
        assert_eq!(base64url(b""), "");
        assert_eq!(base64url(b"f"), "Zg");
        assert_eq!(base64url(b"fo"), "Zm8");
        assert_eq!(base64url(b"foo"), "Zm9v");
        assert_eq!(base64url(&[0xfb, 0xff]), "-_8");
    }
    use super::*;

    fn scratch() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("nd-mirror-{}", crate::model::new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn age(path: &Path) {
        let old = SystemTime::now() - Duration::from_secs(10);
        std::fs::File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(old)
            .unwrap();
    }

    #[test]
    fn it_round_trips_frames_and_refuses_paths_that_leave_the_directory() {
        let files = vec![
            ("a/archive/x".to_string(), vec![1, 2, 3]),
            ("peer.key".to_string(), vec![]),
        ];
        assert_eq!(unframe(&frame(&files)).unwrap(), files);
        assert!(unframe(&frame(&files)[..5]).is_err());
        let dir = scratch();
        assert!(write_file(&dir, "../escape", b"x").is_err());
        assert!(write_file(&dir, "/etc/passwd", b"x").is_err());
        assert!(write_file(&dir, "a/../../b", b"x").is_err());
        write_file(&dir, "workspace/memory/branch/main", b"head").unwrap();
        assert_eq!(
            std::fs::read(dir.join("workspace/memory/branch/main")).unwrap(),
            b"head"
        );
    }

    #[tokio::test]
    async fn it_sends_content_files_once_settled_and_once_acknowledged() {
        let dir = scratch();
        write_file(&dir, "workspace/archive/index/abc", b"block").unwrap();
        write_file(&dir, "workspace/archive/index/new", b"fresh").unwrap();
        write_file(&dir, "workspace/memory/branch/main", b"head").unwrap();
        age(&dir.join("workspace/archive/index/abc"));
        let mirror = Mirror::new(dir.to_str().unwrap(), "k".into(), HashSet::new());

        let snap = mirror.snapshot().await.unwrap();
        assert_eq!(snap["content"], json!(["workspace/archive/index/abc"]));
        assert!(snap["mutable"]["workspace/memory/branch/main"].is_string());
        let framed = mirror
            .files(&["workspace/archive/index/abc".to_string()])
            .unwrap();
        assert_eq!(unframe(&framed).unwrap()[0].1, b"block");
        assert!(
            mirror
                .files(&["workspace/memory/branch/main".into()])
                .is_err()
        );

        // Unacknowledged, it is sent again; acknowledged, never.
        let again = mirror.snapshot().await.unwrap();
        assert_eq!(again["content"], json!(["workspace/archive/index/abc"]));
        mirror.ack(again["id"].as_str().unwrap()).await.unwrap();
        age(&dir.join("workspace/archive/index/new"));
        let last = mirror.snapshot().await.unwrap();
        assert_eq!(last["content"], json!(["workspace/archive/index/new"]));
    }

    #[test]
    fn it_wants_the_key() {
        let mut headers = HeaderMap::new();
        assert!(!keyed("secret", &headers));
        headers.insert("x-mirror-key", "nope".parse().unwrap());
        assert!(!keyed("secret", &headers));
        headers.insert("x-mirror-key", "secret".parse().unwrap());
        assert!(keyed("secret", &headers));
        assert!(!keyed("", &HeaderMap::new()));
    }
}
