//! CSV export / import routes.
//!
//! - `GET  /api/repository/{repo}/branch/{branch}/export` streams
//!   every artifact on the branch out as `text/csv`.
//! - `POST /api/repository/{repo}/branch/{branch}/import` reads a
//!   `text/csv` body and commits each row as an assertion.
//!
//! Both go through the reactor's [`BranchReference::export`] /
//! [`BranchReference::import`] wrappers, so import re-polls
//! subscriptions automatically (the route then broadcasts the new
//! revision so revision/sync badges refresh, the same as
//! `evaluate`). The CSV format lives here; the reactor stays
//! format-agnostic.

use ::axum::{
    body::{Body, Bytes},
    extract::{Path, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use dialog_csv::{CsvExporter, CsvImporter};
use dialog_reactor::admits_export;
use futures_util::StreamExt as _;
use serde::{Deserialize, Serialize};
use std::io::Cursor;
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
use tokio::sync::oneshot;
use tonk_common::log;
use tonk_handler_macros::wasm_compat;
use tonk_schema::upgrade::EarlierExport;

use super::AppState;
use super::evaluate::EvaluatePath;
use super::library::Shipped;
use crate::TonkWorkerError;
use crate::broadcast::{Notification, broadcast};

/// Attribute domain prefixes that are repo governance, not user
/// content, and so are withheld from content CSV export. Every
/// attribute under these domains (`…/member`, `…/name`, `…/inviter`,
/// etc.) is governance.
const GOVERNANCE_DOMAINS: [&str; 2] = ["xyz.tonk.membership", "xyz.tonk.invitation"];

/// Drop CSV rows whose attribute (first `the` column) is in a
/// governance domain, preserving the header and all content rows. The
/// result always ends with a trailing newline.
fn strip_governance_rows(csv: &str) -> String {
    let mut out = String::with_capacity(csv.len());
    for (i, line) in csv.lines().enumerate() {
        let is_governance = i > 0
            && line
                .split(',')
                .next()
                .map(|attr| attr.trim_matches('"'))
                .is_some_and(|attr| GOVERNANCE_DOMAINS.iter().any(|d| attr.starts_with(d)));
        if !is_governance {
            out.push_str(line);
            out.push('\n');
        }
    }
    out
}

/// `GET /api/repository/{repo}/branch/{branch}/export`
///
/// Streams every artifact on the branch as a CSV document
/// (`the,of,as,is` columns). Read-only.
#[wasm_compat]
pub async fn export(
    State(state): State<AppState>,
    Path(path): Path<EvaluatePath>,
    headers: HeaderMap,
) -> Result<Response, TonkWorkerError> {
    if super::names_profile(&state, &path.repo).await {
        let path = ProfileExportPath {
            branch: path.branch,
        };
        return export_profile(State(state), Path(path), headers).await;
    }
    log!("export repo={}, branch={}", path.repo, path.branch);
    let tonk_state = state.read().await;
    let tonk_branch = tonk_state
        .reactor
        .repository(&path.repo)
        .branch(&path.branch);
    let csv = export_branch_csv(&tonk_state, tonk_branch).await?;
    Ok(csv_response(
        &format!("{}-{}.csv", path.repo, path.branch),
        csv,
    ))
}

/// `GET /api/repository/profile:tonk/branch/{branch}/export`
///
/// The profile's counterpart to [`export`]. The profile is a singleton,
/// so there is no `repo` segment and the branch resolves through
/// `profile_repository()` -- the same split `/query`, `/evaluate` and
/// `/transact` already make.
///
/// This is what lets the profile branch be captured as a fixture: its
/// content (delegations, device links, definitions) is otherwise
/// reachable only one query at a time.
#[wasm_compat]
pub async fn export_profile(
    State(state): State<AppState>,
    Path(path): Path<ProfileExportPath>,
    headers: HeaderMap,
) -> Result<Response, TonkWorkerError> {
    log!("export profile branch={}", path.branch);
    let wants_snapshot = headers
        .get(header::ACCEPT)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|accept| accept.contains(SNAPSHOT_MEDIA_TYPE));

    let tonk_state = state.read().await.clone();
    let tonk_branch = tonk_state.reactor.profile_repository().branch(&path.branch);

    // CSV ships FACTS; the snapshot ships the tree itself -- every block
    // and every blob the revision references, which is what a fixture
    // needs to reproduce a real download (delegation envelopes are
    // blobs, and they travel their own channel). The media type names
    // dialog because the format is dialog's snapshot, not tonk's: the
    // bytes are `dialog_repository::Item`s and anything speaking that
    // format can read them.
    if wants_snapshot {
        let body = export_branch_snapshot(&tonk_state, tonk_branch).await?;
        return Ok(snapshot_response(
            &format!("profile-{}.car", path.branch),
            body,
        ));
    }

    let csv = export_branch_csv(&tonk_state, tonk_branch).await?;
    Ok(csv_response(&format!("profile-{}.csv", path.branch), csv))
}

/// Export one branch as CSV, minus governance rows. Shared by the
/// repository and profile routes so the two cannot drift.
async fn export_branch_csv(
    tonk_state: &crate::worker::TonkState,
    tonk_branch: dialog_reactor::BranchReference<'_>,
) -> Result<String, TonkWorkerError> {
    let mut buf: Vec<u8> = Vec::new();
    tonk_branch
        .export(CsvExporter::from(&mut buf))
        .perform(&tonk_state.operator)
        .await
        .map_err(|e| TonkWorkerError::NotFound(e.to_string()))?;

    // Withhold governance facts (membership/invitation) that now live on
    // the content branch alongside user content, so they don't leak into
    // a content import on the other side. CSV is utf8.
    let csv = String::from_utf8(buf)
        .map_err(|e| TonkWorkerError::Internal(format!("export produced non-utf8 csv: {e}")))?;
    Ok(strip_governance_rows(&csv))
}

/// Wrap CSV bytes as a downloadable `text/csv` response.
fn csv_response(filename: &str, csv: String) -> Response {
    let mut response = (StatusCode::OK, Body::from(csv)).into_response();
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_TYPE, "text/csv".parse().unwrap());
    if let Ok(value) = format!("attachment; filename=\"{filename}\"").parse::<header::HeaderValue>()
    {
        headers.insert(header::CONTENT_DISPOSITION, value);
    }
    response
}

/// Media type selecting the whole-tree snapshot instead of CSV.
///
/// The format is dialog's, and so is the codec: see
/// [`dialog_repository::codec`]. Serving it from here rather
/// than re-implementing the framing means the app and dialog's own tests
/// read the same bytes.
pub use dialog_repository::codec::MEDIA_TYPE as SNAPSHOT_MEDIA_TYPE;

/// Export a branch's whole revision -- blocks and blobs -- as a CARv1.
async fn export_branch_snapshot(
    tonk_state: &crate::worker::TonkState,
    tonk_branch: dialog_reactor::BranchReference<'_>,
) -> Result<Vec<u8>, TonkWorkerError> {
    let branch = tonk_branch
        .acquire(&tonk_state.operator)
        .await
        .map_err(|e| TonkWorkerError::NotFound(e.to_string()))?;
    let revision = branch
        .handle()
        .revision()
        .ok_or_else(|| TonkWorkerError::NotFound("branch has no revision".into()))?;
    let root = dialog_common::Blake3Hash::from(*revision.tree.hash());
    let repository = dialog_repository::Repository::from(tonk_state.profile.did());

    // The profile is a PARTIAL replica: login materializes the
    // operational regions and leaves history and coverage by reference,
    // so a plain export dies on the first absent block. Reach for the
    // rest rather than skipping it -- `sparse` would succeed by silently
    // omitting whatever this replica happens not to hold, and a snapshot
    // with invisible holes is worse than one that fails loudly.
    //
    // With no remote configured there is nothing to reach for; sparse is
    // then the honest answer.
    let export = repository
        .snapshot(revision)
        .map_err(|e| TonkWorkerError::Internal(e.to_string()))?
        .export();
    let upstream = match (
        super::identity::local_root(tonk_state).await,
        super::account_state::account_remote(tonk_state).await,
    ) {
        (Ok(root), Ok(remote)) => tonk_account::peer::connect(
            dialog_repository::SiteAddress::from(dialog_remote_ucan::UcanAddress::new(
                remote.as_str(),
            )),
            root.root_did,
            &tonk_state.operator,
        )
        .await
        .ok(),
        _ => None,
    };
    let export = match upstream {
        Some(upstream) => export.download(upstream),
        None => export.sparse(),
    };

    dialog_repository::codec::encode(export.perform(&tonk_state.operator), vec![root])
        .await
        .map_err(|e| TonkWorkerError::Internal(e.to_string()))
}

/// Wrap snapshot bytes as a downloadable response.
fn snapshot_response(filename: &str, body: Vec<u8>) -> Response {
    let mut response = (StatusCode::OK, Body::from(body)).into_response();
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_TYPE, SNAPSHOT_MEDIA_TYPE.parse().unwrap());
    if let Ok(value) = format!("attachment; filename=\"{filename}\"").parse::<header::HeaderValue>()
    {
        headers.insert(header::CONTENT_DISPOSITION, value);
    }
    response
}

/// Path parameters for the profile export route. The profile is a
/// singleton -- no `repo` segment.
#[derive(Debug, Deserialize)]
pub struct ProfileExportPath {
    /// The branch name.
    pub branch: String,
}

/// What `/import` answers.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImportResponse {
    /// The revision the import committed; none where nothing went in.
    pub revision: Option<dialog_repository::Revision>,
    /// Each row, fact or definition that stayed out, with why.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub left_out: Vec<String>,
}

/// `POST /api/repository/{repo}/branch/{branch}/import`
///
/// Reads a `text/csv` body (`the,of,as,is` columns; any other is ignored) and
/// commits what a branch takes of it in one transaction. Returns the
/// revision, broadcast so subscribers refresh, and what stayed out. A file that
/// an earlier release exported goes into a space nobody wrote to, where its
/// person asked for the conversion, and is converted there.
#[wasm_compat]
pub async fn import(
    State(state): State<AppState>,
    Path(path): Path<EvaluatePath>,
    body: Bytes,
) -> Result<axum::Json<ImportResponse>, TonkWorkerError> {
    log!(
        "import repo={}, branch={} ({} bytes)",
        path.repo,
        path.branch,
        body.len()
    );
    let mut earlier = EarlierExport::default();
    let mut rows = CsvImporter::from(Cursor::new(body.to_vec()));
    while let Some(row) = rows.next().await {
        if let Ok(fact) = row {
            earlier.see(fact.the.as_str());
        }
    }
    // The import commits under the branch's write lock, so a read guard is
    // enough.
    let tonk_state = state.read().await;
    let tonk_branch = tonk_state
        .reactor
        .repository(&path.repo)
        .branch(&path.branch);
    tonk_branch
        .may_write()
        .map_err(super::transact::reactor_to_error)?;

    let session = tonk_branch
        .acquire(&tonk_state.operator)
        .await
        .map_err(|e| TonkWorkerError::Router(e.to_string()))?;
    let admits = async || match earlier.is_unconverted() {
        true => admits_export(session.handle(), &Shipped, &tonk_state.operator)
            .await
            .map_err(|refused| TonkWorkerError::Router(refused.to_string())),
        false => Ok(()),
    };
    admits().await?;

    // The import publishes against the head it read, and nothing holds
    // other writers of the branch off meanwhile, so one that loses the
    // head's race reads the head again and imports onto it.
    const IMPORT_ATTEMPTS: usize = 4;
    let mut attempt = 0;
    let imported = loop {
        attempt += 1;
        let importer = CsvImporter::from(Cursor::new(body.to_vec()));
        match tonk_branch
            .import(importer)
            .perform(&tonk_state.operator)
            .await
        {
            Ok(imported) => break imported,
            Err(dialog_reactor::ImportError::Commit(dialog_repository::CommitError::Publish(
                dialog_repository::PublishError::VersionMismatch { .. },
            ))) if attempt < IMPORT_ATTEMPTS => {
                session
                    .handle()
                    .refresh(&tonk_state.operator)
                    .await
                    .map_err(|e| TonkWorkerError::Router(e.to_string()))?;
                // Whoever won it wrote here.
                admits().await?;
            }
            Err(e) => return Err(TonkWorkerError::Router(e.to_string())),
        }
    };

    if let (None, Some(first)) = (&imported.revision, imported.left_out.first()) {
        let count = imported.left_out.len();
        return Err(TonkWorkerError::Router(format!(
            "nothing in the file could be imported; {count} left out, the first: {first}"
        )));
    }

    // What an earlier release wrote among it is converted here, before a sync
    // sends it: a device that got it as it was would convert it as well, and
    // bring back what a person takes away here meanwhile.
    // On a copy, not a guard: the definitions can come over the network.
    let tonk = tonk_state.clone();
    drop(tonk_state);
    let branch = tonk.reactor.repository(&path.repo).branch(&path.branch);
    let mut left_out: Vec<String> = imported.left_out.iter().map(ToString::to_string).collect();
    let mut revision = imported.revision;
    if earlier.is_unconverted() {
        match branch.convert(&tonk.operator).await {
            Ok(converted) => {
                let entries = converted.into_iter().flat_map(|report| report.entries);
                left_out.extend(entries.filter_map(|entry| {
                    let kept = entry.became.err()?;
                    Some(format!("not converted: {}: {kept}", entry.of))
                }));
                super::query::send_and_show(&tonk, branch).await;
            }
            Err(error) => left_out.push(format!(
                "what the file defines is not converted yet, which is tried again when the space \
                 is opened next: {error}"
            )),
        }
        let session = branch
            .acquire(&tonk.operator)
            .await
            .map_err(|e| TonkWorkerError::Router(e.to_string()))?;
        revision = session.handle().revision();
    } else {
        super::query::convert_imported(&tonk, branch).await;
    }

    // Announce the moved head on the branch channel so subscribed
    // UIs refresh their revision/sync badges, the same as
    // `evaluate`. The reactor already re-polled SSE subscriptions.
    if let Some(revision) = &revision {
        broadcast(
            &format!("/api/repository/{}/branch/{}", path.repo, path.branch),
            &Notification {
                branch: path.branch.clone(),
                revision: revision.clone(),
            },
        );
    }

    Ok(axum::Json(ImportResponse { revision, left_out }))
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod earlier_export_tests {
    use super::*;
    use dialog_credentials::Ed25519Signer;
    use dialog_query::{ConceptQuery, Query};
    use dialog_reactor::trial::{Build, helpers::as_of};
    use dialog_varsig::Principal as _;
    use tonk_schema::meta::Name;
    use tonk_schema::prelude::DidExt as _;
    use tonk_schema::upgrade::{EARLIER_EXPORT_HELD, EARLIER_EXPORT_OCCUPIED};

    use crate::router::command::tests::native::test_state;
    use crate::router::repository::put_repository;

    async fn rows(state: &AppState, path: &EvaluatePath) -> usize {
        let state = state.read().await;
        let branch = state.reactor.repository(&path.repo).branch(&path.branch);
        let csv = export_branch_csv(&state, branch).await;
        csv.expect("the branch exports").lines().count()
    }

    /// What `tonk export` of 0.9.5 writes of a space of a person's own.
    const GARDEN: &[u8] = include_bytes!("../../../tonk-migration/tests/stores/garden.csv.zst");

    fn garden() -> Vec<u8> {
        let mut csv = Vec::new();
        let mut packed = ruzstd::decoding::StreamingDecoder::new(GARDEN).unwrap();
        std::io::copy(&mut packed, &mut csv).unwrap();
        csv
    }

    /// An export of 0.5 is held while nobody asked for its conversion. A new
    /// space takes and converts it once its person did, and then takes no
    /// second one. A refusal writes nothing. Native, as the state is; the
    /// browser runs the same handler.
    #[dialog_common::test]
    async fn it_converts_an_export_of_0_5_into_a_new_space_once_asked() {
        let _trial = as_of(Build::Trial);
        let state = test_state().await;
        let made = put_repository(
            State(state.clone()),
            Path("moved".to_owned()),
            HeaderMap::new(),
            Bytes::from(r#"{"branch":{"main":{}}}"#),
        );
        let (_, made) = made.await.expect("a space");
        let path = || EvaluatePath {
            repo: made.0.name.clone(),
            branch: "main".to_owned(),
        };
        let csv = garden();
        let refuses = async |why: &str| {
            let before = rows(&state, &path()).await;
            let refused = import(State(state.clone()), Path(path()), csv.clone().into()).await;
            assert!(
                matches!(&refused, Err(TonkWorkerError::Router(said)) if said == why),
                "{:?}",
                refused.err()
            );
            assert_eq!(rows(&state, &path()).await, before);
        };

        refuses(EARLIER_EXPORT_HELD).await;
        let main = {
            let tonk = state.read().await;
            let at = path();
            let space = tonk.reactor.repository(&at.repo).branch("main");
            space.acquire(&tonk.operator).await.unwrap()
        };
        crate::router::library::convert(main.handle());
        // A page that is open shows what was converted, with nothing asked.
        let names = ConceptQuery::from(Query::<Name>::default());
        let mut page = main.subscribe(names, None, 0);
        while page.try_recv().is_ok() {}
        let taken = import(State(state.clone()), Path(path()), csv.clone().into()).await;
        let taken = taken.expect("it is taken").0;
        let mut shown = Vec::new();
        while let Ok(frame) = page.try_recv() {
            shown.push(format!("{frame:?}"));
        }
        let last = shown.last().expect("the page is told");
        // The page the space opens on has another name in 0.6.
        assert!(last.contains("xyz.tonk/blank:"), "{shown:?}");
        // The fixture has one view and one cell that 0.6 cannot carry.
        let kept = taken.left_out.iter();
        let kept = kept.filter(|out| out.starts_with("not converted: "));
        assert_eq!(kept.count(), 2, "{:?}", taken.left_out);
        assert_eq!(taken.revision, main.handle().revision());
        let tonk = state.read().await.clone();
        assert!(!main.handle().needs_migration(&tonk.operator).await.unwrap());
        let of = ["pet/name:", "p:1"];
        let defined = dialog_reactor::installs::standing(main.handle(), &of, &tonk.operator);
        let defined = defined.await.unwrap();
        for the in ["dialog.concept/value", "xyz.pets.pet/name"] {
            let mut facts = defined.iter();
            assert!(facts.any(|fact| fact.the.as_str() == the), "{the}");
        }
        drop(tonk);
        refuses(EARLIER_EXPORT_OCCUPIED).await;
    }

    /// Another person's space that is mounted and still to be fetched takes
    /// none: the next push would put it among what they have.
    #[dialog_common::test]
    async fn it_takes_no_export_of_0_5_into_a_space_still_to_be_fetched() {
        let state = test_state().await;
        let theirs = Ed25519Signer::generate().await.unwrap().did();
        {
            let tonk = state.read().await.clone();
            let remote = Some("https://example.invalid/ucan/");
            let mounted = crate::router::join::mount_replica(&tonk, &theirs, remote, None);
            mounted.await.expect("it is mounted");
        }
        let main = {
            let tonk = state.read().await;
            let space = tonk.reactor.repository(theirs.repo_key()).branch("main");
            space.acquire(&tonk.operator).await.unwrap()
        };
        crate::router::library::convert(main.handle());
        let path = EvaluatePath {
            repo: theirs.repo_key().to_owned(),
            branch: "main".to_owned(),
        };
        let taken = import(State(state.clone()), Path(path), garden().into()).await;
        assert!(
            matches!(&taken, Err(TonkWorkerError::Router(said)) if said == EARLIER_EXPORT_OCCUPIED),
            "{:?}",
            taken.err()
        );
        assert!(main.handle().revision().is_none());
    }

    /// One of a space that was converted has rows of 0.5 too, and is taken.
    #[dialog_common::test]
    async fn it_imports_an_export_of_a_converted_space() {
        let _trial = as_of(Build::Trial);
        let state = test_state().await;
        let made = put_repository(
            State(state.clone()),
            Path("moved".to_owned()),
            HeaderMap::new(),
            Bytes::from("{}"),
        );
        let (_, made) = made.await.expect("a space");
        let path = || EvaluatePath {
            repo: made.0.name.clone(),
            branch: "main".to_owned(),
        };
        let field = "the:1ZfMCHYrHP1bYBS5y5VFdekM9hxhH4ZzXiGJ4cKxgXB";
        let csv = format!(
            "the,of,as,is,cause\n\
             db.attribute/id,{field},text,xyz.tonk.agent-connection/status,\n\
             db.attribute/pick,{field},entity,last:,\n\
             xyz.tonk.migration/ran,tonk:migration,text,0.6,\n"
        );
        let before = rows(&state, &path()).await;
        let taken = import(State(state.clone()), Path(path()), csv.into()).await;
        assert!(taken.expect("it is taken").0.revision.is_some());
        assert!(rows(&state, &path()).await > before);

        // What a person's own definition of 0.5 became is recorded by the time
        // the import answers, before a sync can send the rows as they came.
        let own = "the:7cVfgArCheMR6Cs4t6vz5rfnqd56vZq4ndaBrY5xkxXy";
        let csv = format!(
            "the,of,as,is,cause\n\
             db.attribute/id,{own},text,xyz.late.plant/name,\n\
             db.attribute/as,{own},entity,text:,\n\
             db.attribute/pick,{own},entity,last:,\n\
             xyz.tonk.migration/ran,tonk:migration,text,0.6,\n"
        );
        let taken = import(State(state.clone()), Path(path()), csv.into()).await;
        assert!(taken.expect("it is taken").0.revision.is_some());
        let state = state.read().await;
        let at = path();
        let branch = state.reactor.repository(&at.repo).branch(&at.branch);
        let csv = export_branch_csv(&state, branch).await;
        let csv = csv.expect("the branch exports");
        let kept = |line: &&str| line.starts_with("xyz.tonk.migration/kept") && line.contains(own);
        assert_eq!(csv.lines().filter(kept).count(), 1, "{csv}");
    }
}

#[cfg(all(test, target_arch = "wasm32", target_os = "unknown"))]
mod tests {
    use wasm_bindgen_test::wasm_bindgen_test_configure;
    wasm_bindgen_test_configure!(run_in_service_worker);

    use ::axum::body::Body;
    use ::axum::http::{Request, StatusCode};
    use tower::ServiceExt;

    use crate::router::{
        AppState, ImportResponse, RepositoryInfo, api_router_from_state, api_router_with_state,
        tests::test_state,
    };

    /// Create a repo via `PUT /api/repository/{label}` and return the
    /// shared state plus the repo's routing key.
    async fn fresh_repo(label: &str) -> (AppState, String) {
        let (app, state, _lsp) = api_router_with_state(test_state().await);
        let response = app
            .oneshot(
                Request::builder()
                    .uri(format!("/api/repository/{label}"))
                    .method("PUT")
                    .header("content-type", "application/json")
                    .body(Body::from("{}"))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::CREATED);
        let body = ::axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let info: RepositoryInfo = serde_json::from_slice(&body).unwrap();
        (state, info.name)
    }

    /// Declare a concept on `main` so the branch has
    /// artifacts to export. Uses the evaluate route so the path is
    /// the real one a client takes.
    async fn seed(state: &AppState, repo: &str) {
        let (app, _lsp) = api_router_from_state(state.clone());
        let doc = "(concept :probe/name :the xyz.tonk.probe/name :as text)";
        let response = app
            .oneshot(
                Request::builder()
                    .uri(format!("/api/repository/{repo}/branch/main/evaluate"))
                    .method("POST")
                    .body(Body::from(doc))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK, "seed evaluate failed");
    }

    async fn get_export(state: &AppState, repo: &str) -> (StatusCode, String, String) {
        let (app, _lsp) = api_router_from_state(state.clone());
        let response = app
            .oneshot(
                Request::builder()
                    .uri(format!("/api/repository/{repo}/branch/main/export"))
                    .method("GET")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = response.status();
        let content_type = response
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .to_owned();
        let bytes = ::axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        (
            status,
            content_type,
            String::from_utf8(bytes.to_vec()).unwrap(),
        )
    }

    async fn post_import(state: &AppState, repo: &str, csv: &str) -> (StatusCode, Vec<u8>) {
        let (app, _lsp) = api_router_from_state(state.clone());
        let response = app
            .oneshot(
                Request::builder()
                    .uri(format!("/api/repository/{repo}/branch/main/import"))
                    .method("POST")
                    .header("content-type", "text/csv")
                    .body(Body::from(csv.to_owned()))
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = response.status();
        let bytes = ::axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        (status, bytes.to_vec())
    }

    /// Export returns a CSV document with the dialog header and at
    /// least one data row for a seeded branch.
    #[dialog_common::test]
    async fn it_exports_branch_artifacts_as_csv() {
        let (state, repo) = fresh_repo("export-test").await;
        seed(&state, &repo).await;

        let (status, content_type, csv) = get_export(&state, &repo).await;
        assert_eq!(status, StatusCode::OK);
        assert!(
            content_type.starts_with("text/csv"),
            "content-type was {content_type:?}",
        );
        assert!(
            csv.starts_with("the,of,as,is\n"),
            "export missing CSV header: {csv}",
        );
        assert!(
            csv.lines().count() > 1,
            "export should have at least one data row: {csv}",
        );
    }

    /// Export from one repo, import into a fresh repo, and confirm
    /// the second repo's export matches — the CSV round-trips through
    /// the HTTP routes.
    #[dialog_common::test]
    async fn it_roundtrips_export_then_import() {
        let (state, source) = fresh_repo("rt-source").await;
        seed(&state, &source).await;
        let (_, _, source_csv) = get_export(&state, &source).await;

        let (_, dest) = fresh_repo("rt-dest").await;
        let (status, body) = post_import(&state, &dest, &source_csv).await;
        assert_eq!(status, StatusCode::OK, "import failed: {body:?}");
        let resp: ImportResponse = serde_json::from_slice(&body).unwrap();
        assert!(resp.revision.is_some());

        // The destination now exports the same artifact rows the
        // source did (header + data, set-equal). Two families are
        // excluded because they are per-repo by construction, not
        // content the round-trip is meant to carry:
        //
        // - membership: each repo stamps its OWN founder membership,
        //   keyed by its own subject DID;
        // - `dialog.db/revision`: the version-control records dialog
        //   writes into the tree, whose issuer and edition belong to
        //   the repo that minted them.
        let (_, _, dest_csv) = get_export(&state, &dest).await;
        let is_artifact_row = |row: &&str| {
            !row.contains("xyz.tonk.membership/") && !row.contains("dialog.db/revision")
        };
        let mut source_rows: Vec<&str> =
            source_csv.lines().skip(1).filter(is_artifact_row).collect();
        let mut dest_rows: Vec<&str> = dest_csv.lines().skip(1).filter(is_artifact_row).collect();
        source_rows.sort_unstable();
        dest_rows.sort_unstable();
        assert_eq!(
            dest_rows, source_rows,
            "round-tripped rows differ\nsource:\n{source_csv}\ndest:\n{dest_csv}",
        );
    }

    /// A repo's content export withholds governance facts
    /// (membership/invitation) that live on the content branch.
    #[dialog_common::test]
    async fn it_excludes_governance_facts_from_export() {
        let (state, repo) = fresh_repo("gov-export").await;
        seed(&state, &repo).await;
        let (_, _, csv) = get_export(&state, &repo).await;
        for line in csv.lines().skip(1) {
            let attr = line.split(',').next().unwrap_or("").trim_matches('"');
            assert!(
                !attr.starts_with("xyz.tonk.membership")
                    && !attr.starts_with("xyz.tonk.invitation"),
                "governance row leaked into export: {line}",
            );
        }
    }

    /// An empty CSV (header only) imports without error and commits
    /// nothing meaningful.
    #[dialog_common::test]
    async fn it_imports_an_empty_csv() {
        let (state, repo) = fresh_repo("empty-import").await;
        let (status, body) = post_import(&state, &repo, "the,of,as,is,cause\n").await;
        assert_eq!(status, StatusCode::OK);
        let answer: ImportResponse = serde_json::from_slice(&body).unwrap();
        assert!(answer.revision.is_none() && answer.left_out.is_empty());
    }
}
