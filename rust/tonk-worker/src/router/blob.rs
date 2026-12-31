//! `GET /api/repository/{repo}/branch/{branch}/blob/{entity}` —
//! serve content-addressed blob bytes from a branch's blob store.

use ::axum::{
    body::Body,
    extract::{Path, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use dialog_corpus::{Entity, Relation, Selector, Value};
use dialog_effects::blob::BlobError;
use dialog_repository::{Blob, CommitError, RepositoryExt as _};
use futures_util::{StreamExt as _, stream};
use serde::{Deserialize, Serialize};
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
use tokio::sync::oneshot;
use tonk_common::log;
use tonk_handler_macros::wasm_compat;

use super::AppState;
use super::claim::RawClaim;
use super::evaluate::EvaluatePath;
use crate::{TonkWorkerError, worker::TonkState};

/// Path parameters for the blob route.
#[derive(Debug, Deserialize)]
pub struct BlobPath {
    /// The repository the blob's branch lives in.
    pub repo: String,
    /// The branch whose blob store holds the bytes.
    pub branch: String,
    /// The `blob:<hash>` entity URI to serve.
    pub entity: String,
}

/// Serve a blob's bytes. The `Content-Type` is read from the blob's
/// `xyz.tonk.blob/content-type` fact (as asserted by `tonk blob add`),
/// defaulting to `application/octet-stream` when none is recorded.
///
/// The whole blob is buffered before responding — fine for images;
/// streaming is a later refinement.
#[wasm_compat]
pub async fn serve(
    State(state): State<AppState>,
    Path(params): Path<BlobPath>,
) -> Result<Response, TonkWorkerError> {
    let entity: Entity = params.entity.parse().map_err(|e| {
        TonkWorkerError::Router(format!("Invalid blob entity '{}': {}", params.entity, e))
    })?;
    if entity.blob_hash().is_none() {
        return Err(TonkWorkerError::Router(format!(
            "Not a blob reference: {}",
            params.entity
        )));
    }

    hydrate_media(&state, &params.repo, &params.branch, &entity).await?;

    let tonk = state.read().await;
    let repo = tonk
        .profile
        .space(&params.repo)
        .load()
        .perform(&tonk.operator)
        .await
        .map_err(|e| {
            TonkWorkerError::NotFound(format!("Repository '{}' not found: {}", params.repo, e))
        })?;
    let branch = repo
        .branch(params.branch.as_str())
        .open()
        .perform(&tonk.operator)
        .await
        .map_err(|e| {
            TonkWorkerError::Internal(format!("Failed to open branch '{}': {}", params.branch, e))
        })?;

    // Media type from the asset's metadata, if asserted: the current
    // attribute, or the legacy one blobs were described with before.
    let content_type = match first_text(&branch, &tonk.operator, MEDIA_TYPE, &entity).await? {
        Some(media_type) => media_type,
        None => first_text(&branch, &tonk.operator, LEGACY_CONTENT_TYPE, &entity)
            .await?
            .unwrap_or_else(|| "application/octet-stream".to_string()),
    };

    // Blob bytes from the branch's content-addressed store.
    let mut reader = match Blob::from(entity)
        .read(branch.blobs())
        .perform(&tonk.operator)
        .await
    {
        Ok(reader) => reader,
        Err(CommitError::Blob(BlobError::NotFound(_))) => {
            return Err(TonkWorkerError::NotFound(format!(
                "blob not available: {}",
                params.entity
            )));
        }
        Err(e) => return Err(TonkWorkerError::Internal(format!("read blob: {}", e))),
    };
    let mut bytes = Vec::new();
    while let Some(chunk) = reader
        .next()
        .await
        .map_err(|e| TonkWorkerError::Internal(format!("read blob chunk: {}", e)))?
    {
        bytes.extend_from_slice(&chunk);
    }

    let mut response = (StatusCode::OK, Body::from(bytes)).into_response();
    if let Ok(value) = HeaderValue::from_str(&content_type) {
        response.headers_mut().insert(header::CONTENT_TYPE, value);
    }
    Ok(response)
}

/// JSON body of a successful `POST …/blob`.
#[derive(Debug, Serialize)]
pub struct BlobUploadResponse {
    /// The content-addressed `blob:<hash>` entity the bytes were stored under.
    pub entity: String,
    /// MIME type recorded for the blob (from the request `Content-Type`).
    #[serde(rename = "contentType")]
    pub content_type: String,
    /// File name recorded for the blob (header value, existing fact, or the entity string).
    pub name: String,
    /// Size of the stored bytes.
    pub size: usize,
}

/// The asset media type attribute every writer records (`:tonk/asset`).
const MEDIA_TYPE: &str = "tonk.dialog.asset/media-type";
/// The asset name attribute every writer records (`:tonk/asset`).
const NAME: &str = "tonk.dialog.asset/name";
/// The asset's own address as a text: what `<tonk-upload>` says in its event
/// as `.detail.blob`. A page reads no entity off an event, so a rule finds the
/// asset that was uploaded by this (`:asset/address`).
const ADDRESS: &str = "tonk.dialog.asset/address";
/// The media type blobs were described with before `:tonk/asset`, which
/// older blobs and templates writing `:tonk/blob` themselves still carry.
const LEGACY_CONTENT_TYPE: &str = "xyz.tonk.blob/content-type";
/// The legacy name attribute, read beside [`NAME`] for the same reason.
const LEGACY_NAME: &str = "xyz.tonk.blob/name";

/// The current text value of `attribute` on `entity`, if any. A failed
/// read is logged and treated as absent: these facts describe content
/// the route can still serve without them.
async fn first_text(
    branch: &dialog_repository::Branch,
    operator: &crate::worker::DefaultOperator,
    attribute: &str,
    entity: &Entity,
) -> Result<Option<String>, TonkWorkerError> {
    let attribute: Relation = attribute
        .parse()
        .map_err(|e| TonkWorkerError::Internal(format!("bad attribute: {e}")))?;
    let stream = branch
        .claims()
        .select(Selector::new().the(attribute).of(entity.clone()))
        .perform(operator)
        .await
        .map_err(|e| TonkWorkerError::Internal(format!("metadata query: {e}")))?;
    tokio::pin!(stream);
    Ok(match stream.next().await {
        Some(Ok(artifact)) => artifact
            .value()
            .ok()
            .and_then(|value| String::try_from(value).ok()),
        Some(Err(e)) => {
            log!("blob: metadata query error: {:?}", e);
            None
        }
        None => None,
    })
}

/// Move `branch` of the space at `repo` to this release's storage format,
/// once per process, before a blob import: the import commits the asset
/// fact into the branch directly, not through the reactor, and a commit
/// into a branch an earlier release wrote is refused.
async fn migrate_once(tonk: &TonkState, repo: &str, branch: &str) -> Result<(), TonkWorkerError> {
    let branch_of = tonk.reactor.repository(repo).branch(branch);
    super::query::move_once(tonk, branch_of)
        .await
        .map(|_| ())
        .map_err(|error| {
            TonkWorkerError::Internal(format!("migrating '{repo}/{branch}' failed: {error}"))
        })
}

/// Handler for `POST /api/repository/{repo}/branch/{branch}/blob`.
///
/// Buffers the request body, writes it into the branch's content-addressed
/// blob store, and asserts the asset's `tonk.dialog.asset/address`,
/// `tonk.dialog.asset/media-type` and `tonk.dialog.asset/name` facts — the name fact is always asserted, defaulting
/// to an existing fact (on a headerless re-upload) or the entity string when
/// the `X-Tonk-Blob-Name` header is absent — so the read route (`serve`, above) and
/// `<tonk-display model=xyz.tonk/blob>` work immediately. Idempotent by content
/// address: re-uploading the same bytes returns the same entity and
/// re-asserts the same (cardinality-one) facts.
///
/// The blob bytes are written directly to the branch's blob store (as
/// `serve`, above, reads them back), which needs no reactor involvement —
/// it's raw content-addressed storage, not a claim. The metadata facts,
/// though, go through the *reactor's* transaction (`tonk.reactor.repository
/// (..).branch(..).transaction()`), matching `claim::assert_claim`'s commit
/// path, not a bare `Repository::branch(..).open()` handle's — that's the
/// path with subscription re-polling, so following up the commit with
/// `run_scheduled_polls` makes the new facts visible to subscribers
/// immediately, the same as every other write route in this file's crate.
#[wasm_compat]
pub async fn upload(
    State(state): State<AppState>,
    Path(path): Path<EvaluatePath>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Result<Response, TonkWorkerError> {
    if body.is_empty() {
        return Err(TonkWorkerError::Router("empty upload body".to_string()));
    }
    let content_type = headers
        .get(axum::http::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .filter(|s| !s.is_empty())
        .unwrap_or("application/octet-stream")
        .to_string();
    let name = headers
        .get("x-tonk-blob-name")
        .and_then(|v| v.to_str().ok())
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string());
    let size = body.len();

    // A read guard: the blob commit takes the branch's write lock and the
    // metadata commit its transactor, so nothing here needs the state to
    // itself, and a write guard would queue behind any sync in flight.
    let tonk = state.read().await;

    // Ingest bytes into the content-addressed store. Direct branch access
    // (as `serve` reads from) — the blob store isn't part of the claim/fact
    // graph, so it doesn't go through the reactor.
    let repository = tonk
        .profile
        .space(&path.repo)
        .load()
        .perform(&tonk.operator)
        .await
        .map_err(|e| {
            TonkWorkerError::NotFound(format!("Repository '{}' not found: {e}", path.repo))
        })?;
    migrate_once(&tonk, &path.repo, path.branch.as_str()).await?;
    let branch_handle = repository
        .branch(path.branch.as_str())
        .open()
        .perform(&tonk.operator)
        .await
        .map_err(|e| {
            TonkWorkerError::Internal(format!("Failed to open branch '{}': {e}", path.branch))
        })?;

    let chunks = vec![Ok::<_, BlobError>(body.to_vec())];
    let entity = Blob::import(stream::iter(chunks))
        .write(branch_handle.blobs())
        .perform(&tonk.operator)
        .await
        .map_err(|e| TonkWorkerError::Internal(format!("write blob: {e}")))?;

    // Assert extrinsic metadata as ordinary facts on the blob entity,
    // mirroring `tonk blob add`. Committed through the reactor (like
    // `claim::assert_claim`), then drain the scheduled poll so subscribers
    // on this branch see the new facts.
    let media_type_attr: Relation = MEDIA_TYPE
        .parse()
        .map_err(|e| TonkWorkerError::Internal(format!("bad attribute: {e}")))?;
    let name_attr: Relation = NAME
        .parse()
        .map_err(|e| TonkWorkerError::Internal(format!("bad attribute: {e}")))?;
    let address_attr: Relation = ADDRESS
        .parse()
        .map_err(|e| TonkWorkerError::Internal(format!("bad attribute: {e}")))?;

    // Effective name: an explicit header wins; otherwise an already-
    // asserted name fact is preserved, current or legacy (a raw re-upload
    // must not clobber a good name with the hash default); otherwise the
    // entity string. The name fact must always land — the `:tonk/asset`
    // concept query matches only rows with every field present, so a
    // nameless asset would never reach the seeded media view.
    let name = match name {
        Some(n) => n,
        None => match first_text(&branch_handle, &tonk.operator, NAME, &entity).await? {
            Some(existing) => existing,
            None => first_text(&branch_handle, &tonk.operator, LEGACY_NAME, &entity)
                .await?
                .unwrap_or_else(|| entity.to_string()),
        },
    };

    let tx = tonk
        .reactor
        .repository(&path.repo)
        .branch(&path.branch)
        .transaction()
        .assert(RawClaim {
            the: media_type_attr,
            of: entity.clone(),
            is: Value::String(content_type.clone()),
            policy: dialog_corpus::Cardinality::One,
        })
        .assert(RawClaim {
            the: name_attr,
            of: entity.clone(),
            is: Value::String(name.clone()),
            policy: dialog_corpus::Cardinality::One,
        })
        .assert(RawClaim {
            the: address_attr,
            of: entity.clone(),
            is: Value::String(entity.to_string()),
            policy: dialog_corpus::Cardinality::One,
        });
    tx.commit()
        .perform(&tonk.operator)
        .await
        .map_err(|e| TonkWorkerError::Internal(format!("assert metadata: {e}")))?;

    tonk.reactor.run_scheduled_polls(&tonk.operator).await;

    let payload = BlobUploadResponse {
        entity: entity.to_string(),
        content_type,
        name,
        size,
    };
    let json = serde_json::to_string(&payload)
        .map_err(|e| TonkWorkerError::Internal(format!("serialize: {e}")))?;
    let mut response = (StatusCode::OK, json).into_response();
    response.headers_mut().insert(
        axum::http::header::CONTENT_TYPE,
        axum::http::HeaderValue::from_static("application/json"),
    );
    Ok(response)
}

#[cfg(all(test, target_arch = "wasm32", target_os = "unknown"))]
mod tests {
    use wasm_bindgen_test::wasm_bindgen_test_configure;
    wasm_bindgen_test_configure!(run_in_service_worker);

    use std::sync::Arc;

    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use dialog_repository::{Blob, RepositoryExt as _};
    use futures_util::stream;
    use tower::ServiceExt;

    use crate::api_router_from_state;
    use crate::router::tests::{put_repo, test_state};

    /// Read back what the branch holds under `attribute` for `entity`.
    async fn fact(
        app_state: &Arc<crate::StateLock<crate::TonkState>>,
        repo: &str,
        attribute: &str,
        entity: &str,
    ) -> Option<String> {
        let guard = app_state.read().await;
        let repository = guard
            .profile
            .space(repo)
            .load()
            .perform(&guard.operator)
            .await
            .unwrap();
        let branch = repository
            .branch("main")
            .open()
            .perform(&guard.operator)
            .await
            .unwrap();
        super::first_text(
            &branch,
            &guard.operator,
            attribute,
            &entity.parse().unwrap(),
        )
        .await
        .unwrap()
    }

    async fn post(
        app: &axum::Router,
        uri: String,
        body: Body,
        name: Option<&str>,
    ) -> serde_json::Value {
        let mut request = Request::builder()
            .uri(uri)
            .method("POST")
            .header("content-type", "image/png");
        if let Some(name) = name {
            request = request.header("x-tonk-blob-name", name);
        }
        let response = app
            .clone()
            .oneshot(request.body(body).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        serde_json::from_slice(&bytes).unwrap()
    }

    /// An upload describes the asset with the `:tonk/asset` attributes
    /// alone; the legacy ones are left to blobs that already carry them.
    #[dialog_common::test]
    async fn it_records_an_upload_with_the_asset_attributes() {
        let tonk = test_state().await;
        let app_state = Arc::new(crate::StateLock::new(tonk));
        let (app, _lsp) = api_router_from_state(app_state.clone());
        let repo = put_repo(&app, "blob-asset-attributes").await;

        let json = post(
            &app,
            format!("/api/repository/{repo}/branch/main/blob"),
            Body::from(b"\x89PNG\r\n\x1a\nnew".to_vec()),
            Some("new.png"),
        )
        .await;
        let entity = json["entity"].as_str().unwrap();

        assert_eq!(
            fact(&app_state, &repo, super::MEDIA_TYPE, entity)
                .await
                .as_deref(),
            Some("image/png")
        );
        assert_eq!(
            fact(&app_state, &repo, super::NAME, entity)
                .await
                .as_deref(),
            Some("new.png")
        );
        assert_eq!(
            fact(&app_state, &repo, super::ADDRESS, entity)
                .await
                .as_deref(),
            Some(entity),
            "a rule finds it by what the upload's event says"
        );
        assert_eq!(
            fact(&app_state, &repo, super::LEGACY_CONTENT_TYPE, entity).await,
            None
        );
        assert_eq!(
            fact(&app_state, &repo, super::LEGACY_NAME, entity).await,
            None
        );
    }

    /// A blob named the legacy way keeps its name when the same bytes are
    /// uploaded again without one, rather than falling back to its hash.
    #[dialog_common::test]
    async fn it_keeps_a_legacy_name_on_a_nameless_re_upload() {
        let tonk = test_state().await;
        let app_state = Arc::new(crate::StateLock::new(tonk));
        let (app, _lsp) = api_router_from_state(app_state.clone());
        let repo = put_repo(&app, "blob-legacy-name").await;
        let payload = b"\x89PNG\r\n\x1a\nlegacy".to_vec();

        let entity = post(
            &app,
            format!("/api/repository/{repo}/branch/main/blob"),
            Body::from(payload.clone()),
            Some("ignored.png"),
        )
        .await["entity"]
            .as_str()
            .unwrap()
            .to_string();
        // Make it look like a blob from before `:tonk/asset`: only the
        // legacy name, through the ordinary claim routes.
        for (method, attribute, value) in [
            ("retract", super::NAME, "ignored.png"),
            ("assert", super::LEGACY_NAME, "legacy.png"),
        ] {
            let response = app
                .clone()
                .oneshot(
                    Request::builder()
                        .uri(format!(
                            "/api/repository/{repo}/branch/main/claim/{method}/{entity}/{attribute}"
                        ))
                        .method("POST")
                        .header("content-type", "text/plain")
                        .body(Body::from(value))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::OK, "{method} {attribute}");
        }
        assert_eq!(fact(&app_state, &repo, super::NAME, &entity).await, None);

        let json = post(
            &app,
            format!("/api/repository/{repo}/branch/main/blob"),
            Body::from(payload),
            None,
        )
        .await;
        assert_eq!(json["name"], "legacy.png");
    }

    #[dialog_common::test]
    async fn it_serves_blob_bytes_with_the_asserted_content_type() {
        let tonk = test_state().await;
        let app_state = Arc::new(crate::StateLock::new(tonk));
        let (app, _lsp) = api_router_from_state(app_state.clone());
        let repo = put_repo(&app, "blob-serve").await;

        // Write a blob straight into the branch store. `Blob::import(...).write(...)`
        // returns the content-addressed `blob:<hash>` entity directly — the same
        // value `tonk blob add` returns.
        let payload = b"\x89PNG\r\n\x1a\nhello".to_vec();
        let entity = {
            let guard = app_state.read().await;
            let repository = guard
                .profile
                .space(&repo)
                .load()
                .perform(&guard.operator)
                .await
                .unwrap();
            let branch = repository
                .branch("main")
                .open()
                .perform(&guard.operator)
                .await
                .unwrap();
            let chunks = vec![Ok::<_, dialog_effects::blob::BlobError>(payload.clone())];
            Blob::import(stream::iter(chunks))
                .write(branch.blobs())
                .perform(&guard.operator)
                .await
                .unwrap()
        };

        // Assert its content-type fact through the HTTP claim route.
        let assert = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(format!(
                        "/api/repository/{repo}/branch/main/claim/assert/{entity}/xyz.tonk.blob/content-type"
                    ))
                    .method("POST")
                    .header("content-type", "text/plain")
                    .body(Body::from("image/png"))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(assert.status(), StatusCode::OK);

        // GET the bytes back.
        let resp = app
            .oneshot(
                Request::builder()
                    .uri(format!("/api/repository/{repo}/branch/main/blob/{entity}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(
            resp.headers().get("content-type").unwrap(),
            "image/png",
            "a blob described the legacy way is served with its content type",
        );
        let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        assert_eq!(body.as_ref(), payload.as_slice());
    }

    #[dialog_common::test]
    async fn it_uploads_bytes_and_serves_them_back() {
        let tonk = test_state().await;
        let app_state = Arc::new(crate::StateLock::new(tonk));
        let (app, _lsp) = api_router_from_state(app_state.clone());
        let repo = put_repo(&app, "blob-upload").await;

        let payload = b"\x89PNG\r\n\x1a\nupload".to_vec();

        // Upload via the new POST route.
        let up = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(format!("/api/repository/{repo}/branch/main/blob"))
                    .method("POST")
                    .header("content-type", "image/png")
                    .header("x-tonk-blob-name", "shot.png")
                    .body(Body::from(payload.clone()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(up.status(), StatusCode::OK);
        let body = axum::body::to_bytes(up.into_body(), usize::MAX)
            .await
            .unwrap();
        let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
        let entity = json["entity"].as_str().unwrap().to_string();
        assert!(
            entity.starts_with("asset:"),
            "entity is an asset ref: {entity}"
        );
        assert_eq!(json["contentType"], "image/png");
        assert_eq!(json["name"], "shot.png");
        assert_eq!(json["size"], payload.len());

        // The GET route serves the same bytes + Content-Type from the asserted fact.
        let got = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(format!("/api/repository/{repo}/branch/main/blob/{entity}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(got.status(), StatusCode::OK);
        assert_eq!(got.headers().get("content-type").unwrap(), "image/png");
        let got_body = axum::body::to_bytes(got.into_body(), usize::MAX)
            .await
            .unwrap();
        assert_eq!(got_body.as_ref(), payload.as_slice());

        // Idempotent: same bytes → same entity.
        let up2 = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(format!("/api/repository/{repo}/branch/main/blob"))
                    .method("POST")
                    .header("content-type", "image/png")
                    .body(Body::from(payload.clone()))
                    .unwrap(),
            )
            .await
            .unwrap();
        let body2 = axum::body::to_bytes(up2.into_body(), usize::MAX)
            .await
            .unwrap();
        let json2: serde_json::Value = serde_json::from_slice(&body2).unwrap();
        assert_eq!(
            json2["entity"], entity,
            "content-addressed: re-upload yields same entity"
        );
        assert_eq!(
            json2["name"], "shot.png",
            "re-upload preserves the name fact"
        );

        // Empty body → 400.
        let empty = app
            .oneshot(
                Request::builder()
                    .uri(format!("/api/repository/{repo}/branch/main/blob"))
                    .method("POST")
                    .header("content-type", "image/png")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(empty.status(), StatusCode::BAD_REQUEST);
    }

    /// The blob route accepts a body at its configured buffered-upload ceiling.
    #[dialog_common::test]
    async fn it_accepts_an_upload_at_the_buffered_limit() {
        let tonk = test_state().await;
        let app_state = Arc::new(crate::StateLock::new(tonk));
        let (app, _lsp) = api_router_from_state(app_state.clone());
        let repo = put_repo(&app, "blob-large").await;

        let expected_size = 64 * 1024 * 1024;
        let payload = vec![0xabu8; expected_size];
        let up = app
            .oneshot(
                Request::builder()
                    .uri(format!("/api/repository/{repo}/branch/main/blob"))
                    .method("POST")
                    .header("content-type", "application/octet-stream")
                    .body(Body::from(payload))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            up.status(),
            StatusCode::OK,
            "a 64 MiB upload lands at the configured buffered limit",
        );
        let body = axum::body::to_bytes(up.into_body(), usize::MAX)
            .await
            .unwrap();
        let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(json["size"], expected_size);
    }

    #[dialog_common::test]
    async fn it_defaults_the_name_fact_to_the_entity_when_no_header_is_sent() {
        let tonk = test_state().await;
        let app_state = Arc::new(crate::StateLock::new(tonk));
        let (app, _lsp) = api_router_from_state(app_state.clone());
        let repo = put_repo(&app, "blob-name-default").await;

        // Upload with no X-Tonk-Blob-Name header.
        let up = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(format!("/api/repository/{repo}/branch/main/blob"))
                    .method("POST")
                    .header("content-type", "application/pdf")
                    .body(Body::from(b"%PDF-1.4 nameless".to_vec()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(up.status(), StatusCode::OK);
        let body = axum::body::to_bytes(up.into_body(), usize::MAX)
            .await
            .unwrap();
        let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
        let entity = json["entity"].as_str().unwrap().to_string();
        assert_eq!(
            json["name"], entity,
            "no header: the name fact defaults to the content-addressed entity string",
        );
    }

    #[dialog_common::test]
    async fn it_preserves_an_existing_name_on_a_headerless_reupload() {
        let tonk = test_state().await;
        let app_state = Arc::new(crate::StateLock::new(tonk));
        let (app, _lsp) = api_router_from_state(app_state.clone());
        let repo = put_repo(&app, "blob-name-keep").await;
        let payload = b"%PDF-1.4 named".to_vec();

        // First upload names the blob.
        let up = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(format!("/api/repository/{repo}/branch/main/blob"))
                    .method("POST")
                    .header("content-type", "application/pdf")
                    .header("x-tonk-blob-name", "report.pdf")
                    .body(Body::from(payload.clone()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(up.status(), StatusCode::OK);

        // A headerless re-upload of the same bytes keeps the asserted name
        // rather than clobbering it with the hash default.
        let up2 = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(format!("/api/repository/{repo}/branch/main/blob"))
                    .method("POST")
                    .header("content-type", "application/pdf")
                    .body(Body::from(payload))
                    .unwrap(),
            )
            .await
            .unwrap();
        let body2 = axum::body::to_bytes(up2.into_body(), usize::MAX)
            .await
            .unwrap();
        let json2: serde_json::Value = serde_json::from_slice(&body2).unwrap();
        assert_eq!(
            json2["name"], "report.pdf",
            "headerless re-upload preserves the existing name fact",
        );
    }

    #[dialog_common::test]
    async fn it_rejects_a_non_blob_entity() {
        let tonk = test_state().await;
        let app_state = Arc::new(crate::StateLock::new(tonk));
        let (app, _lsp) = api_router_from_state(app_state.clone());
        let repo = put_repo(&app, "blob-reject").await;

        // A well-formed entity that is not a blob reference must be rejected
        // before it can be used to read arbitrary fact bytes.
        let resp = app
            .oneshot(
                Request::builder()
                    .uri(format!("/api/repository/{repo}/branch/main/blob/id:alice"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    }
}

// Compatibility for images deferred by older Welcome-space builds.
fn internal(error: impl std::fmt::Display) -> TonkWorkerError {
    TonkWorkerError::Internal(format!("welcome media: {error}"))
}
#[derive(Deserialize)]
struct Media {
    entity: dialog_corpus::Entity,
    url: String,
}

fn bundled_media() -> Result<Vec<Media>, TonkWorkerError> {
    serde_json::from_str(include_str!(
        "../../../tonk-core/assets/library/onboarding-media.json"
    ))
    .map_err(internal)
}

async fn import_blob(
    tonk: &TonkState,
    branch: &dialog_repository::Branch,
    expected: &dialog_corpus::Entity,
    bytes: Vec<u8>,
) -> Result<(), TonkWorkerError> {
    // Verify before writing anything, including the branch's blob index.
    if expected.blob_hash() != Some(*blake3::hash(&bytes).as_bytes()) {
        return Err(internal("bundled blob hash mismatch"));
    }
    let chunks = futures_util::stream::iter(vec![Ok::<_, dialog_effects::blob::BlobError>(bytes)]);
    let entity = Blob::import(chunks)
        .write(branch.blobs())
        .perform(&tonk.operator)
        .await
        .map_err(internal)?;
    // Compared by hash: the import names what it stored `asset:<hash>`,
    // while older Welcome spaces reference it as `blob:<hash>`.
    if entity.blob_hash() != expected.blob_hash() {
        return Err(internal("bundled blob hash mismatch"));
    }
    Ok(())
}

async fn hydrate_media(
    state: &AppState,
    key: &str,
    branch_name: &str,
    entity: &dialog_corpus::Entity,
) -> Result<(), TonkWorkerError> {
    // By hash: older Welcome spaces name their images `blob:<hash>`, and
    // dialog now names content `asset:<hash>`.
    let Some(media) = bundled_media()?.into_iter().find(|media| {
        media.entity.blob_hash().is_some() && media.entity.blob_hash() == entity.blob_hash()
    }) else {
        return Ok(());
    };
    // Read guards only, never the write one. This runs on every request
    // for a starter image, and a writer queues behind any sync holding its
    // read guard across a round trip, then stalls every request that
    // arrives after it. The import needs no exclusion of its own: the
    // commit recording the asset takes the branch's write lock, and
    // recording an asset the branch already records mints nothing.
    {
        let tonk = state.read().await;
        let branch = media_branch(&tonk, key, branch_name).await?;
        if has_media(&tonk, &branch, entity).await? {
            return Ok(());
        }
    }
    // No guard while the bytes are fetched: on a cache miss they come
    // over the network.
    let bytes = fetch_media(&media.url).await?;
    let tonk = state.read().await;
    let branch = media_branch(&tonk, key, branch_name).await?;
    if has_media(&tonk, &branch, entity).await? {
        return Ok(());
    }
    import_blob(&tonk, &branch, entity, bytes).await
}

/// The branch a starter image is hydrated into, moved to this release's
/// storage format first (see [`migrate_once`]).
async fn media_branch(
    tonk: &TonkState,
    key: &str,
    branch_name: &str,
) -> Result<dialog_repository::Branch, TonkWorkerError> {
    let repository = tonk
        .profile
        .space(key)
        .load()
        .perform(&tonk.operator)
        .await
        .map_err(internal)?;
    migrate_once(tonk, key, branch_name).await?;
    repository
        .branch(branch_name)
        .open()
        .perform(&tonk.operator)
        .await
        .map_err(internal)
}

/// Whether `branch` already holds the starter image `entity`. Only this
/// immutable, compiled-in allowlist is ever filled in: the caller has
/// resolved its authorized repository and branch, and the bytes become
/// ordinary branch blobs, so export/sync and later offline reads work.
async fn has_media(
    tonk: &TonkState,
    branch: &dialog_repository::Branch,
    entity: &dialog_corpus::Entity,
) -> Result<bool, TonkWorkerError> {
    match Blob::from(entity.clone())
        .read(branch.blobs())
        .perform(&tonk.operator)
        .await
    {
        Ok(_) => Ok(true),
        Err(dialog_repository::CommitError::Blob(dialog_effects::blob::BlobError::NotFound(_))) => {
            Ok(false)
        }
        Err(error) => Err(internal(error)),
    }
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
async fn fetch_media(url: &str) -> Result<Vec<u8>, TonkWorkerError> {
    use wasm_bindgen::JsCast as _;
    use wasm_bindgen_futures::JsFuture;
    #[wasm_bindgen::prelude::wasm_bindgen]
    extern "C" {
        #[wasm_bindgen(catch, js_name = tonkBundledAsset)]
        async fn bundled_asset(path: &str) -> Result<wasm_bindgen::JsValue, wasm_bindgen::JsValue>;
    }
    let response: web_sys::Response = bundled_asset(url)
        .await
        .and_then(|v| v.dyn_into())
        .map_err(|e| internal(format!("fetch {url}: {e:?}")))?;
    if !response.ok() {
        return Err(internal(format!("fetch {url}: HTTP {}", response.status())));
    }
    let bytes = JsFuture::from(
        response
            .array_buffer()
            .map_err(|e| internal(format!("media body: {e:?}")))?,
    )
    .await
    .map_err(|e| internal(format!("media body: {e:?}")))?;
    Ok(js_sys::Uint8Array::new(&bytes).to_vec())
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
async fn fetch_media(url: &str) -> Result<Vec<u8>, TonkWorkerError> {
    match url {
        "/library/welcome-CmZq5URy2ucFKNyZCFUtHiNvEaUNK4Z8UstvzwbjREFG.webp" => Ok(include_bytes!("../../../tonk-core/assets/library/welcome-CmZq5URy2ucFKNyZCFUtHiNvEaUNK4Z8UstvzwbjREFG.webp").to_vec()),
        "/library/welcome-9hKHdfALCDKRL5z3Xkn2JUM72DWSzsSBwAvdbyaPF2sU.webp" => Ok(include_bytes!("../../../tonk-core/assets/library/welcome-9hKHdfALCDKRL5z3Xkn2JUM72DWSzsSBwAvdbyaPF2sU.webp").to_vec()),
        _ => Err(internal("unknown bundled media")),
    }
}
