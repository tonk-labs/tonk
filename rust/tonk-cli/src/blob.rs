//! `tonk blob` — content-addressed blob ingest, readback, listing.
//!
//! `add` streams a local file into the branch's blob store
//! (`Blob::import(..).write(branch.blobs())`), which returns the
//! content-addressed `blob:<hash>` [`Entity`] directly, and asserts
//! extrinsic metadata (media type, file name) as ordinary facts on
//! that entity using the standard library's `tonk:asset` attributes
//! (`tonk.dialog.asset/media-type`, `tonk.dialog.asset/name`). `cat`
//! reads a blob's bytes back out by reference. `ls` enumerates those
//! metadata facts, and the legacy `xyz.tonk.blob/*` ones blobs were
//! described with before (see [`ls`]).

use std::path::Path;

use dialog_corpus::Entity;
use dialog_effects::blob::BlobError as UpstreamBlobError;
use dialog_query::Attribute;
use dialog_reactor::BranchSession;
use dialog_repository::{Blob, CommitError};
use thiserror::Error;

use crate::site::TonkSite;

/// Failure modes shared by [`add`], [`attach`], [`cat`], and [`ls`].
#[derive(Debug, Error)]
pub enum BlobError {
    /// Reading the source file failed.
    #[error("i/o: {0}")]
    Io(#[from] std::io::Error),
    /// Acquiring the branch, writing the blob, or asserting its
    /// metadata failed.
    #[error("{0}")]
    Site(String),
    /// The referenced blob isn't available locally or from the
    /// remote.
    #[error("blob not available locally or from the remote: {0}")]
    NotFound(String),
}

impl crate::Coded for BlobError {
    /// Map to a process exit code.
    fn exit_code(&self) -> crate::ExitCode {
        match self {
            BlobError::Io(_) => crate::ExitCode::IoError,
            BlobError::Site(_) => crate::ExitCode::CommitError,
            BlobError::NotFound(_) => crate::ExitCode::IoError,
        }
    }
}

/// Result of [`add`]: the blob's content-addressed entity plus the
/// metadata that was asserted alongside it.
pub struct AddOutcome {
    /// The `blob:<hash>` entity the bytes were stored under.
    pub entity: Entity,
    /// Size of the ingested file, in bytes.
    pub size: u64,
    /// MIME type asserted for the blob (inferred or overridden).
    pub content_type: String,
}

/// A blob attached to a branch without asserting or changing fact metadata.
#[derive(Debug)]
pub struct AttachOutcome {
    /// The content-addressed entity derived from the imported bytes.
    pub entity: Entity,
    /// Number of imported bytes.
    pub size: u64,
}

/// Attach a file's bytes to a named branch without asserting metadata.
pub async fn attach(
    site: &TonkSite,
    branch: &str,
    path: &Path,
) -> Result<AttachOutcome, BlobError> {
    let file = tokio::fs::File::open(path).await?;
    let size = file.metadata().await?.len();

    use futures_util::StreamExt as _;
    let source = tokio_util::io::ReaderStream::new(file).map(|chunk| {
        chunk
            .map(|bytes| bytes.to_vec())
            .map_err(|error| dialog_effects::blob::BlobError::Storage(error.to_string()))
    });
    let session = site
        .named_branch(branch)
        .await
        .map_err(|error| BlobError::Site(format!("acquire branch {branch:?}: {error}")))?;
    let entity = Blob::import(Box::pin(source))
        .write(session.handle().blobs())
        .perform(&site.operator)
        .await
        .map_err(|error| BlobError::Site(format!("write blob: {error}")))?;

    Ok(AttachOutcome { entity, size })
}

/// Map a file extension to a MIME type. Keep in sync with
/// tonk-worker's `mime_for_extension` until the two are
/// consolidated (planned for the display milestone).
fn mime_for_extension(ext: &str) -> String {
    match ext.to_ascii_lowercase().as_str() {
        "html" | "htm" => "text/html".to_string(),
        "css" => "text/css".to_string(),
        "js" | "mjs" => "application/javascript".to_string(),
        "json" => "application/json".to_string(),
        "txt" => "text/plain".to_string(),
        "md" => "text/markdown".to_string(),
        "svg" => "image/svg+xml".to_string(),
        "png" => "image/png".to_string(),
        "jpg" | "jpeg" => "image/jpeg".to_string(),
        "gif" => "image/gif".to_string(),
        "webp" => "image/webp".to_string(),
        "wasm" => "application/wasm".to_string(),
        other => format!("application/{other}"),
    }
}

/// An asset an `!include/asset` named while a document expanded. Nothing
/// is stored yet: [`describe`] asserts it on the document's transaction,
/// and the commit stores its bytes in the same revision as the facts that
/// point at it, so a dry run, or a rejected document, stores nothing.
#[derive(Debug, Clone)]
pub struct Included {
    /// The content, named `asset:<hash>` by its hash.
    pub asset: dialog_corpus::Asset,
    /// MIME type inferred from the included path's extension.
    pub content_type: String,
    /// File name of the included path.
    pub name: String,
}

impl Included {
    /// Name the bytes read from `path`. Idempotent like [`add`]: the
    /// same bytes always name the same entity, so re-evaluating an
    /// unchanged document changes nothing.
    pub fn new(path: &Path, bytes: Vec<u8>) -> Result<Self, BlobError> {
        let asset = dialog_corpus::Asset::new(bytes);
        let entity = asset
            .entity()
            .map_err(|e| BlobError::Site(format!("name blob: {e}")))?;
        Ok(Self {
            content_type: resolve_content_type(path, None),
            name: file_name(path).unwrap_or_else(|| entity.to_string()),
            asset,
        })
    }

    /// The content-addressed entity fields refer to it by.
    pub fn entity(&self) -> Entity {
        self.asset
            .entity()
            .expect("an asset's entity was formed when it was included")
    }
}

/// Assert an included asset on `transaction`, which stores its bytes when
/// the transaction commits, along with the media type and name [`add`]
/// asserts, so the seeded media view renders it.
pub fn describe<B: dialog_repository::Line>(
    transaction: dialog_repository::Transaction<B>,
    blob: &Included,
) -> dialog_repository::Transaction<B> {
    let entity = blob.entity();
    transaction
        .assert(blob.asset.clone())
        .assert(MediaType::of(entity.clone()).is(blob.content_type.clone()))
        .assert(Name::of(entity).is(blob.name.clone()))
}

/// What an add would write, without writing any of it.
///
/// The `--dry-run` counterpart to [`add`]. It deliberately carries no
/// `blob:<hash>`: the hash is a property of the imported bytes, and the
/// import is the write. Reporting one would mean writing the blob and
/// then declining to commit the metadata that makes it findable, which
/// leaves an orphan in the store — the opposite of what a dry run
/// promises.
#[derive(Debug, Clone)]
pub struct AddPlan {
    /// Size in bytes of the file that would be imported.
    pub size: u64,
    /// The MIME type that would be asserted.
    pub content_type: String,
    /// The name that would be asserted.
    pub name: String,
}

/// Resolve what [`add`] would do to `path`, touching neither the blob
/// store nor the branch.
///
/// Still opens the file, so an unreadable path fails here as it would
/// in a real add rather than being reported as a successful preview.
pub async fn plan(path: &Path, content_type: Option<String>) -> Result<AddPlan, BlobError> {
    let content_type = resolve_content_type(path, content_type);
    let file = tokio::fs::File::open(path).await?;
    Ok(AddPlan {
        size: file.metadata().await?.len(),
        content_type,
        name: file_name(path).unwrap_or_else(|| path.display().to_string()),
    })
}

/// The MIME type to assert: the override if given, else inferred from
/// the extension, else a generic binary type.
fn resolve_content_type(path: &Path, content_type: Option<String>) -> String {
    content_type.unwrap_or_else(|| {
        path.extension()
            .and_then(|e| e.to_str())
            .map(mime_for_extension)
            .unwrap_or_else(|| "application/octet-stream".to_string())
    })
}

/// The file name to assert, absent for a path that has none (`.`, `..`).
fn file_name(path: &Path) -> Option<String> {
    path.file_name().and_then(|n| n.to_str()).map(str::to_owned)
}

/// Ingest `path` into the site's blob store, returning its
/// content-addressed reference. Idempotent: adding the same bytes
/// twice yields the same `blob:<hash>` entity both times.
///
/// `content_type` overrides the extension-inferred MIME type.
/// Asserts `tonk.dialog.asset/media-type` (always) and
/// `tonk.dialog.asset/name` (always; defaults to the entity string when
/// `path` has no file name) on the blob entity in one transaction.
///
/// Commits but does not sync. Callers that want the pull-before /
/// push-after every other write verb performs wrap this in
/// [`crate::auto_sync::around_commit`], which is what the CLI does.
pub async fn add(
    site: &TonkSite,
    path: &Path,
    content_type: Option<String>,
) -> Result<AddOutcome, BlobError> {
    let content_type = resolve_content_type(path, content_type);
    let name = file_name(path);

    let file = tokio::fs::File::open(path).await?;
    let size = file.metadata().await?.len();

    // Stream the file lazily: the blob import takes a fallible stream
    // (`Stream<Item = Result<Vec<u8>, dialog_effects::blob::BlobError>>`),
    // so a mid-read I/O error propagates through the write (and
    // surfaces here as `BlobError::Site`) instead of either buffering
    // the whole file up front to check for it, or silently dropping it
    // by filtering a fallible reader-stream down to an infallible one
    // (which would ingest a truncated file "successfully" under a
    // valid hash). The whole file is never held in memory at once.
    use futures_util::StreamExt as _;
    let source = tokio_util::io::ReaderStream::new(file).map(|chunk| {
        chunk
            .map(|bytes| bytes.to_vec())
            .map_err(|e| dialog_effects::blob::BlobError::Storage(e.to_string()))
    });

    let session = site
        .branch()
        .await
        .map_err(|e| BlobError::Site(format!("acquire branch: {e}")))?;
    // `Blob::import(..).write(..)` returns the content-addressed
    // `blob:<hash>` entity directly (entity-keyed blob API).
    let entity = Blob::import(Box::pin(source))
        .write(session.handle().blobs())
        .perform(&site.operator)
        .await
        .map_err(|e| BlobError::Site(format!("write blob: {e}")))?;

    // Extrinsic metadata as ordinary facts on the blob entity.
    // `name` always lands: the `tonk:blob` concept query behind the
    // seeded media view matches only rows with every field present, so
    // a nameless blob would never render. A path with no file name
    // (`.`/`..`) falls back to the content-addressed entity string.
    let name = name.unwrap_or_else(|| entity.to_string());
    let _turn = site
        .turn(session.handle().name())
        .await
        .map_err(|e| BlobError::Site(format!("wait for the branch: {e}")))?;
    session
        .handle()
        .transact(|transaction| {
            std::future::ready(Ok::<_, dialog_repository::CommitError>(
                transaction
                    .assert(MediaType::of(entity.clone()).is(content_type.clone()))
                    .assert(Name::of(entity.clone()).is(name.clone())),
            ))
        })
        .perform(&site.operator)
        .await
        .map_err(|e| BlobError::Site(format!("assert metadata: {e}")))?;

    Ok(AddOutcome {
        entity,
        size,
        content_type,
    })
}

/// Write a blob's bytes to `out`, returning the number of bytes
/// written.
///
/// `reference` must be a `blob:<hash>` [`Entity`] URI, as returned
/// by [`add`]. A reference that doesn't parse as a `blob:` entity
/// is rejected before touching the branch. A well-formed reference
/// that isn't available locally or from the remote surfaces as
/// [`BlobError::NotFound`].
pub async fn cat(
    site: &TonkSite,
    reference: &str,
    out: &mut (impl tokio::io::AsyncWrite + Unpin),
) -> Result<u64, BlobError> {
    let entity: Entity = reference
        .parse()
        .map_err(|e| BlobError::Site(format!("invalid reference: {e}")))?;
    if entity.blob_hash().is_none() {
        return Err(BlobError::Site(format!(
            "not a blob reference: {reference}"
        )));
    }

    let session = site
        .branch()
        .await
        .map_err(|e| BlobError::Site(format!("acquire branch: {e}")))?;
    let mut reader = match Blob::from(entity)
        .read(session.handle().blobs())
        .perform(&site.operator)
        .await
    {
        Ok(r) => r,
        Err(CommitError::Blob(UpstreamBlobError::NotFound(_))) => {
            return Err(BlobError::NotFound(format!(
                "blob not available locally or from the remote: {reference}"
            )));
        }
        Err(e) => {
            return Err(BlobError::Site(format!("read blob: {e}")));
        }
    };

    use tokio::io::AsyncWriteExt as _;
    let mut written = 0u64;
    while let Some(chunk) = reader
        .next()
        .await
        .map_err(|e| BlobError::Site(format!("read: {e}")))?
    {
        written += chunk.len() as u64;
        out.write_all(&chunk).await?;
    }
    out.flush().await?;
    Ok(written)
}

/// One row of [`ls`]: a blob's entity, plus the metadata facts
/// [`add`] asserted alongside it.
#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LsRow {
    /// The blob's `blob:<hash>` entity.
    pub entity: Entity,
    /// Asserted MIME type, if any.
    pub content_type: Option<String>,
    /// Asserted file name, if any.
    pub name: Option<String>,
}

/// Enumerate the branch's blobs from their metadata facts, sorted by
/// entity.
///
/// Fact-driven, not index-driven. The dialog-db pin's blob API is
/// entity-keyed (read and write by `blob:<hash>`) and exposes no way
/// to walk the blobs a branch holds, so this reads the other half of
/// what [`add`] wrote: the `tonk.dialog.asset/media-type` and
/// `tonk.dialog.asset/name` claims on the blob entity, or the legacy
/// `xyz.tonk.blob/content-type` and `xyz.tonk.blob/name` ones. Every
/// ingest path that means a blob to be found again asserts them —
/// [`add`] here, `!include/asset`, and the worker's upload route in
/// the browser.
///
/// Two consequences worth knowing. Bytes attached without metadata
/// (see [`attach`], which deployment uses) are invisible to this
/// listing; and a row proves a fact was asserted, not that the bytes
/// are on this device — a blob whose claims synced ahead of its
/// content still lists, and [`cat`] is what reports it missing.
///
/// Size is absent for the same reason the index is: the pin offers no
/// size effect, and reading each blob through to its end to count
/// bytes would make listing cost as much as downloading.
pub async fn ls(site: &TonkSite) -> Result<Vec<LsRow>, BlobError> {
    let session = site
        .branch()
        .await
        .map_err(|e| BlobError::Site(format!("acquire branch: {e}")))?;
    // Assets written by this release carry `tonk.dialog.asset/*`; older
    // ones, and those a template writes itself, carry `xyz.tonk.blob/*`.
    // Read both, the current attribute winning where an asset has both.
    let mut content_types = claims_by_entity(site, &session, legacy::ContentType::the())
        .await
        .map_err(|e| BlobError::Site(format!("content-type enumeration: {e}")))?;
    content_types.extend(
        claims_by_entity(site, &session, MediaType::the())
            .await
            .map_err(|e| BlobError::Site(format!("media-type enumeration: {e}")))?,
    );
    let mut names = claims_by_entity(site, &session, legacy::Name::the())
        .await
        .map_err(|e| BlobError::Site(format!("name enumeration: {e}")))?;
    names.extend(
        claims_by_entity(site, &session, Name::the())
            .await
            .map_err(|e| BlobError::Site(format!("name enumeration: {e}")))?,
    );

    // A blob is listed if it carries either fact: `add` writes both,
    // but a hand-authored claim need not, and a half-described blob is
    // still one the author can `cat`.
    let mut entities: Vec<Entity> = content_types
        .keys()
        .chain(names.keys())
        .filter(|entity| entity.blob_hash().is_some())
        .cloned()
        .collect();
    entities.sort_by_key(|entity| entity.to_string());
    entities.dedup();

    Ok(entities
        .into_iter()
        .map(|entity| LsRow {
            content_type: content_types.get(&entity).cloned(),
            name: names.get(&entity).cloned(),
            entity,
        })
        .collect())
}

/// Select every current claim under `the` and index it by subject.
/// Both blob metadata attributes are cardinality-one, so the last
/// value for an entity is its only value.
async fn claims_by_entity(
    site: &TonkSite,
    session: &BranchSession,
    the: dialog_query::attribute::Relation,
) -> Result<std::collections::HashMap<Entity, String>, String> {
    use dialog_query::{AttributeQuery, Output as _, Term, attribute};

    let claims: Vec<dialog_query::Claim> = session
        .handle()
        .query()
        .select(AttributeQuery::new(
            Term::from(the),
            Term::<Entity>::var("of"),
            Term::<dialog_query::Any>::var("is"),
            Term::<attribute::Cause>::blank(),
            None,
        ))
        .perform(&site.operator)
        .try_vec()
        .await
        .map_err(|e| format!("{e:?}"))?;

    Ok(claims
        .into_iter()
        .filter_map(|claim| match claim.is {
            dialog_corpus::Value::String(value) => Some((claim.of, value)),
            _ => None,
        })
        .collect())
}

/// Media type of an asset's content. Matches the standard library's
/// `tonk:asset` concept (`tonk.dialog.asset/media-type`).
#[derive(Attribute, Clone)]
#[domain("tonk.dialog.asset")]
struct MediaType(String);

/// Human-readable file name of an asset. Matches the standard
/// library's `tonk:asset` concept (`tonk.dialog.asset/name`).
#[derive(Attribute, Clone)]
#[domain("tonk.dialog.asset")]
struct Name(String);

/// The attributes blobs were described with before `tonk:asset`: the
/// standard library's `tonk:blob` concept. Nothing here writes them any
/// more, but blobs recorded with them, and templates that still write
/// them, are read alongside the current ones.
mod legacy {
    use dialog_query::Attribute;

    /// MIME type of a blob's content (`xyz.tonk.blob/content-type`).
    #[derive(Attribute, Clone)]
    #[domain("xyz.tonk.blob")]
    pub(super) struct ContentType(String);

    /// File name of a blob (`xyz.tonk.blob/name`).
    #[derive(Attribute, Clone)]
    #[domain("xyz.tonk.blob")]
    pub(super) struct Name(String);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The `#[derive(Attribute)]` naming convention (struct name to
    /// kebab-case) must land on exactly the URIs Task 8 put in
    /// `core.yaml`'s `tonk:blob` concept. If this ever drifts, the
    /// yaml and the derive have gone out of sync and one of them
    /// needs to change — not this test.
    #[test]
    fn derived_attribute_uris_match_the_standard_library() {
        assert_eq!(MediaType::the().to_string(), "tonk.dialog.asset/media-type");
        assert_eq!(Name::the().to_string(), "tonk.dialog.asset/name");
        assert_eq!(
            legacy::ContentType::the().to_string(),
            "xyz.tonk.blob/content-type"
        );
        assert_eq!(legacy::Name::the().to_string(), "xyz.tonk.blob/name");
    }
}
