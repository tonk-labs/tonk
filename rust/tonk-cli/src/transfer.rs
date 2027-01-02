//! `tonk export` / `tonk import` — CSV round-trip of a branch's
//! artifacts.
//!
//! Wraps dialog's `Branch::export()` / `Branch::import()` with
//! `dialog_csv`'s CSV exporter / importer. Like [`crate::sync`],
//! this talks to dialog directly — tonk has no SSE clients, so it
//! skips the reactor wrapper the worker uses, but to convert what an earlier
//! release exported.

use std::path::PathBuf;

use dialog_csv::{CsvExporter, CsvImporter};
use dialog_reactor::{ExportRefused, admits_export};
use dialog_repository::{ImportedFacts, LeftOut};
use futures_util::StreamExt as _;
use thiserror::Error;
use tokio::io::AsyncWriteExt;
use tonk_schema::upgrade::EarlierExport;

use crate::ExitCode;
use crate::site::{BRANCH_NAME, REPO_NAME, TonkSite};
use crate::trial::Shipped;

/// Failure modes for [`export`] / [`import`].
#[derive(Debug, Error)]
pub enum TransferError {
    /// An I/O error reading or writing a file / stdout.
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),

    /// The dialog export stream failed.
    #[error("export failed: {0}")]
    Export(dialog_corpus::DialogCorpusError),

    /// The dialog import / commit failed.
    #[error("import failed: {0}")]
    Import(dialog_repository::CommitError),

    /// The file defines concepts the way tonk 0.5 stored them, and this space
    /// does not take it.
    #[error(transparent)]
    EarlierRelease(ExportRefused),

    /// The file of an earlier release went in, and is not converted.
    #[error(
        "the file was imported and is not converted yet: {0}. The space tries again when it is opened next"
    )]
    Unconverted(String),

    /// Whatever read stdout closed it before the export finished, as
    /// `tonk export | head` does. Not a failure: the reader got what it
    /// asked for, but the export was not written out in full.
    #[error("stdout closed before the export finished")]
    ReaderClosed,
}

impl crate::Coded for TransferError {
    /// Map to a process exit code.
    fn exit_code(&self) -> ExitCode {
        match self {
            TransferError::Io(_) => ExitCode::IoError,
            TransferError::ReaderClosed => ExitCode::Success,
            TransferError::EarlierRelease(_) => ExitCode::AnalyzeError,
            TransferError::Export(_) | TransferError::Import(_) | TransferError::Unconverted(_) => {
                ExitCode::CommitError
            }
        }
    }
}

/// Where an [`export`] writes its CSV.
pub enum Destination {
    /// Write to the given file path.
    File(PathBuf),
    /// Write to stdout.
    Stdout,
}

/// What a CSV import would feed to the branch without committing it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ImportPlan {
    /// Compatible artifacts that would be asserted.
    pub artifacts: usize,
    /// Incompatible rows the committing importer would skip.
    pub skipped: usize,
    /// Whether an earlier release exported the file, so that it is converted.
    pub converts: bool,
}

/// What an [`import`] did.
#[derive(Debug)]
pub struct Imported {
    /// The commit, and what the branch did not take.
    pub facts: ImportedFacts,
    /// What a file of an earlier release defines that could not be converted,
    /// each with why. It stays as it was.
    pub kept: Vec<String>,
}

/// Read and validate a CSV import without changing the branch `branch`. A file
/// of an earlier release is refused as [`import`] refuses it.
pub async fn plan_import(
    site: &TonkSite,
    branch: &str,
    path: &PathBuf,
) -> Result<ImportPlan, TransferError> {
    let plan = read_plan(path).await?;
    if plan.converts {
        let session = site.named_branch(branch).await;
        let session = session
            .map_err(|e| std::io::Error::other(format!("acquire branch {branch:?}: {e}")))?;
        admits_export(session.handle(), &Shipped, &site.operator)
            .await
            .map_err(TransferError::EarlierRelease)?;
    }
    Ok(plan)
}

async fn read_plan(path: &PathBuf) -> Result<ImportPlan, TransferError> {
    let file = tokio::fs::File::open(path).await?;
    let mut importer = CsvImporter::from(file);
    let mut plan = ImportPlan {
        artifacts: 0,
        skipped: 0,
        converts: false,
    };
    let mut earlier = EarlierExport::default();
    while let Some(row) = importer.next().await {
        match row {
            Ok(fact) => {
                earlier.see(fact.the.as_str());
                plan.artifacts += 1;
            }
            Err(_) => plan.skipped += 1,
        }
    }
    plan.converts = earlier.is_unconverted();
    Ok(plan)
}

/// Export every artifact on the site's `main` branch as CSV to
/// `destination`. Returns the number of bytes written.
/// [`export`] for a named branch.
///
/// Branches carry separate data and migrate separately, so an upgrade walks
/// them one at a time rather than assuming `main` is the whole space.
pub async fn export_branch(
    site: &TonkSite,
    branch: &str,
    destination: Destination,
) -> Result<usize, TransferError> {
    let session = site
        .named_branch(branch)
        .await
        .map_err(|e| std::io::Error::other(format!("acquire branch {branch:?}: {e}")))?;
    export_session(&session, site, destination).await
}

/// Write the site's `main` branch out as CSV.
pub async fn export(site: &TonkSite, destination: Destination) -> Result<usize, TransferError> {
    let session = site
        .branch()
        .await
        .map_err(|e| std::io::Error::other(format!("acquire branch: {e}")))?;
    export_session(&session, site, destination).await
}

/// Write one already-acquired branch out as CSV.
async fn export_session(
    session: &dialog_reactor::BranchSession,
    site: &TonkSite,
    destination: Destination,
) -> Result<usize, TransferError> {
    // Buffer in memory: the dialog exporter wants an `AsyncWrite`,
    // and we want a byte count + a single flush to the real sink.
    let mut buf: Vec<u8> = Vec::new();
    session
        .handle()
        .export(CsvExporter::from(&mut buf))
        .perform(&site.operator)
        .await
        .map_err(TransferError::Export)?;

    let len = buf.len();
    match destination {
        Destination::File(path) => {
            let mut file = tokio::fs::File::create(&path).await?;
            file.write_all(&buf).await?;
            file.flush().await?;
        }
        Destination::Stdout => write_stdout(&mut crate::invocation::stdout(), &buf).await?,
    }
    Ok(len)
}

/// Write `buf` to stdout, treating a reader that hung up early (a
/// broken pipe) as [`TransferError::ReaderClosed`] rather than an I/O
/// failure. Any other write error is still an error.
async fn write_stdout<W>(out: &mut W, buf: &[u8]) -> Result<(), TransferError>
where
    W: tokio::io::AsyncWrite + Unpin,
{
    let written = match out.write_all(buf).await {
        Ok(()) => out.flush().await,
        Err(err) => Err(err),
    };
    match written {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::BrokenPipe => {
            Err(TransferError::ReaderClosed)
        }
        Err(err) => Err(err.into()),
    }
}

/// Import artifacts from a CSV file at `path`, committing each row
/// as an assertion on the site's `main` branch in one transaction.
/// Returns the commit, and what it didn't take ([`left_out`]).
pub async fn import(site: &TonkSite, path: &PathBuf) -> Result<Imported, TransferError> {
    import_branch(site, BRANCH_NAME, path).await
}

/// [`import`] onto a named branch.
///
/// A file that an earlier release exported is taken by a branch nobody wrote
/// to, where its person asked for the conversion, and converted there.
pub async fn import_branch(
    site: &TonkSite,
    branch: &str,
    path: &PathBuf,
) -> Result<Imported, TransferError> {
    let plan = plan_import(site, branch, path).await?;
    let file = tokio::fs::File::open(path).await?;
    let session = site
        .named_branch(branch)
        .await
        .map_err(|e| std::io::Error::other(format!("acquire branch {branch:?}: {e}")))?;
    let facts = session
        .handle()
        .import(CsvImporter::from(file))
        .perform(&site.operator)
        .await
        .map_err(TransferError::Import)?;
    let mut kept = Vec::new();
    if plan.converts {
        let failed =
            |reason: &dyn std::fmt::Display| TransferError::Unconverted(reason.to_string());
        let report = site
            .reactor
            .repository(REPO_NAME)
            .branch(branch)
            .convert(&site.operator)
            .await
            .map_err(|e| failed(&e))?;
        kept.extend(
            report
                .into_iter()
                .flat_map(|report| report.entries)
                .filter_map(|entry| {
                    Some(format!(
                        "not converted: {}: {}",
                        entry.of,
                        entry.became.err()?
                    ))
                }),
        );
    }
    Ok(Imported { facts, kept })
}

/// How many of the things an import left out are named one by one.
const NAMED: usize = 20;

/// What `imported` didn't take or convert, a line for each and why, for stderr.
/// Nothing where it took everything.
///
/// The record of the commits a file was exported from is not among them:
/// every file has it, and a copy has commits of its own.
pub fn left_out(imported: &Imported) -> Vec<String> {
    let own = |one: &&LeftOut| !matches!(one, LeftOut::Fact { fact, .. } if fact.the.as_str().starts_with("dialog.db/"));
    let said: Vec<&LeftOut> = imported.facts.left_out.iter().filter(own).collect();
    let mut lines: Vec<String> = said
        .iter()
        .take(NAMED)
        .map(|one| format!("left out: {one}"))
        .collect();
    if said.len() > NAMED {
        lines.push(format!("left out: {} more", said.len() - NAMED));
    }
    lines.extend(imported.kept.iter().cloned());
    lines
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::pin::Pin;
    use std::task::{Context, Poll};

    #[cfg(target_arch = "wasm32")]
    use wasm_bindgen_test::wasm_bindgen_test_configure;
    #[cfg(target_arch = "wasm32")]
    wasm_bindgen_test_configure!(run_in_browser);

    /// A sink whose writes and flushes all fail with one error kind.
    struct Failing(std::io::ErrorKind);

    impl tokio::io::AsyncWrite for Failing {
        fn poll_write(
            self: Pin<&mut Self>,
            _: &mut Context<'_>,
            _: &[u8],
        ) -> Poll<std::io::Result<usize>> {
            Poll::Ready(Err(self.0.into()))
        }

        fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<std::io::Result<()>> {
            Poll::Ready(Err(self.0.into()))
        }

        fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<std::io::Result<()>> {
            Poll::Ready(Ok(()))
        }
    }

    #[dialog_common::test]
    async fn it_reports_a_closed_reader_as_success() {
        let mut out = Failing(std::io::ErrorKind::BrokenPipe);
        let err = write_stdout(&mut out, b"a,b\n").await.unwrap_err();
        assert!(matches!(err, TransferError::ReaderClosed), "{err:?}");
        assert_eq!(crate::Coded::exit_code(&err), ExitCode::Success);
    }

    #[dialog_common::test]
    async fn it_still_fails_on_other_write_errors() {
        let mut out = Failing(std::io::ErrorKind::PermissionDenied);
        let err = write_stdout(&mut out, b"a,b\n").await.unwrap_err();
        assert!(matches!(err, TransferError::Io(_)), "{err:?}");
        assert_eq!(crate::Coded::exit_code(&err), ExitCode::IoError);
    }

    #[dialog_common::test]
    async fn it_writes_the_whole_buffer() {
        let mut out = Vec::new();
        write_stdout(&mut out, b"a,b\n").await.unwrap();
        assert_eq!(out, b"a,b\n");
    }
}
