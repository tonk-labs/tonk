//! Retain complete signed heads for native historical checkout.
//!
//! Dialog's in-tree log contains ancestry and claims, but not the old signed
//! tree roots. Keep heads observed by this CLI in repository-local memory,
//! outside application history. These receipts are local, not replicated.

use dialog_capability::Subject;
use dialog_effects::MethodExt as _;
use dialog_effects::Rejection;
use dialog_effects::memory::MemoryError;
use dialog_effects::memory::prelude::*;
use dialog_peer::{Peer, Session};
use dialog_repository::Revision;
use dialog_storage::provider::storage::NativeSpace;

const SPACE: &str = "tonk/revisions";

/// Retain a signed head without changing any branch or application fact.
pub(crate) async fn remember(
    subject: Subject,
    bytes: &[u8],
    env: &Peer<NativeSpace, Session>,
) -> Result<(), MemoryError> {
    let revision: Revision = serde_ipld_dagcbor::from_slice(bytes)
        .map_err(|error| MemoryError::Storage(error.to_string()))?;
    revision
        .verify()
        .map_err(|error| MemoryError::Storage(error.to_string()))?;
    for key in [
        format!("version/{}", revision.version()),
        format!("tree/{}", revision.tree.to_string().trim_start_matches('#')),
    ] {
        let mut attempt = 1;
        loop {
            let published = subject
                .clone()
                .writer()
                .memory()
                .space(SPACE)
                .cell(key.clone())
                .publish(bytes.to_vec(), None)
                .perform(env)
                .await;
            match published {
                Ok(_) => break,
                // Processes that observe the same head retain it under the
                // same key with the same bytes, and the file store refuses
                // the second while the first holds the entry's lock. Wait
                // for it and write again rather than warn: nothing is lost.
                Err(error) if attempt < RETAIN_ATTEMPTS && held(&error) => {
                    tokio::time::sleep(crate::queue::backoff(attempt)).await;
                    attempt += 1;
                }
                Err(error) => return Err(error),
            }
        }
    }
    Ok(())
}

/// How often retaining one entry is tried while another process writes it.
const RETAIN_ATTEMPTS: u32 = 8;

/// Whether the file store refused a write because another process holds
/// the entry's lock.
fn held(error: &MemoryError) -> bool {
    matches!(error, MemoryError::Rejected(Rejection::Unavailable { .. }))
}

/// Validate a log version or a tree hash and return its receipt key.
pub fn key(reference: &str) -> Result<String, crate::log::LogError> {
    if reference.contains('@') {
        return crate::log::parse_version(reference).map(|version| format!("version/{version}"));
    }
    use base58::FromBase58 as _;
    let hash = reference.strip_prefix('#').unwrap_or(reference);
    let bytes = hash.from_base58().unwrap_or_default();
    if bytes.len() != 32 {
        return Err(crate::log::LogError::InvalidVersion(reference.to_owned()));
    }
    Ok(format!("tree/{hash}"))
}

/// Resolve a retained, verified head on this repository.
pub async fn resolve(site: &crate::site::TonkSite, key: &str) -> anyhow::Result<Option<Revision>> {
    let saved = site
        .repository
        .subject()
        .reader()
        .memory()
        .space(SPACE)
        .cell(key)
        .resolve()
        .perform(site.operator.inner())
        .await?;
    let Some(saved) = saved else { return Ok(None) };
    let revision: Revision = serde_ipld_dagcbor::from_slice(&saved.content)?;
    revision.verify()?;
    anyhow::ensure!(
        key == format!("version/{}", revision.version())
            || key == format!("tree/{}", revision.tree.to_string().trim_start_matches('#')),
        "saved revision does not match {key}"
    );
    Ok(Some(revision))
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::site::{SiteConfig, TonkSite};
    use crate::space::SpaceStore;
    use dialog_effects::storage::Directory;
    use std::time::Duration;

    /// Two processes that retain one head write the same entry. The one
    /// that finds the other's lock there waits for it, and then retains.
    #[dialog_common::test]
    async fn it_retains_a_head_once_another_process_lets_go_of_its_entry() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path().join("site");
        let config = SiteConfig {
            profile_name: "retains".into(),
            profile_directory: Directory::At(dir.path().join("profiles").display().to_string()),
            require_account: false,
            provision_account_spaces: false,
            account_store: SpaceStore::at(dir.path().join("state")),
        };
        let site = TonkSite::init_at_with(&root, config).await?;
        let index = root.join("main/memory/tonk/revisions/version");
        let entry = std::fs::read_dir(&index)?
            .filter_map(|entry| Some(entry.ok()?.path()))
            .find(|path| path.extension().is_none())
            .expect("a head of the new space is retained");
        let head = std::fs::read(&entry)?;
        let lock = entry.with_file_name(format!(
            "{}.lock",
            entry.file_name().unwrap().to_string_lossy()
        ));
        std::fs::remove_file(&entry)?;
        std::fs::write(
            &lock,
            format!("{} other", std::os::unix::process::parent_id()),
        )?;

        let refused = site
            .repository
            .subject()
            .writer()
            .memory()
            .space(SPACE)
            .cell(format!(
                "version/{}",
                entry.file_name().unwrap().to_string_lossy()
            ))
            .publish(head.clone(), None)
            .perform(site.operator.inner())
            .await
            .expect_err("the entry is held");
        assert!(held(&refused), "{refused:?}");

        let freed = lock.clone();
        let other = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(20)).await;
            std::fs::remove_file(freed)
        });
        remember(
            site.repository.subject().into(),
            &head,
            site.operator.inner(),
        )
        .await?;
        other.await??;
        assert_eq!(std::fs::read(&entry)?, head);
        Ok(())
    }
}
