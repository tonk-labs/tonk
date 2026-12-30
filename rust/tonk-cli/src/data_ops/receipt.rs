//! Assert receipts keep commit, local verification, and remote delivery separate.

use serde::Serialize;
use serde_json::Value;

use super::{DataOpError, WriteOptions};
use crate::output::Format;
use crate::rows::{instances, render_instances};
use crate::shape::Shape;
use crate::{auto_sync, eval, site::TonkSite};

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Verification {
    status: &'static str,
    scope: &'static str,
    revision: Option<String>,
    rows: Value,
    error: Option<String>,
    #[serde(skip)]
    notation: String,
}

impl Verification {
    fn not_run() -> Self {
        Self {
            status: "not-run",
            scope: "local",
            revision: None,
            rows: Value::Array(vec![]),
            error: None,
            notation: String::new(),
        }
    }

    fn from_read(result: Result<(Option<String>, Value, String), DataOpError>) -> Self {
        match result {
            Ok((revision, rows, notation)) => Self {
                status: if rows.as_array().is_some_and(|rows| !rows.is_empty()) {
                    "verified"
                } else {
                    "not-matched"
                },
                scope: "local",
                revision,
                rows,
                error: None,
                notation,
            },
            Err(error) => Self {
                status: "failed",
                error: Some(error.to_string()),
                ..Self::not_run()
            },
        }
    }
}

/// Read `entity` back where every requested value holds: its whole state, and
/// nothing where one of them doesn't.
async fn verify(
    site: &TonkSite,
    shape: &Shape,
    concept: &str,
    entity: &str,
    pairs: &[(String, String)],
) -> Result<(Option<String>, Value, String), DataOpError> {
    let doc = shape.query(Some(entity), pairs)?;
    let read =
        eval::run_against_site(site, eval::Source::Written(doc), eval::Options::default()).await?;
    let revision = read.response.revision_before.as_ref();
    let revision = revision.map(|revision| revision.tree.to_string());
    let io = |error: anyhow::Error| DataOpError::Io(error.to_string());
    let found = instances(shape, &read.response.matches_after).map_err(io)?;
    let rows = render_instances(&found, Format::Json, concept).map_err(io)?;
    let notation = render_instances(&found, Format::Notation, concept).map_err(io)?;
    Ok((
        revision,
        serde_json::from_str(&rows).map_err(|error| DataOpError::Io(error.to_string()))?,
        notation,
    ))
}

pub(super) struct Request<'a> {
    pub shape: &'a Shape,
    pub concept: &'a str,
    /// The entity written of.
    pub entity: &'a str,
    /// Whether it was named for this write.
    pub new: bool,
    pub pairs: &'a [(String, String)],
    pub write: WriteOptions,
    pub json: bool,
}

pub(super) async fn render(
    site: &TonkSite,
    request: Request<'_>,
    outcome: eval::Outcome,
    sync: auto_sync::SyncReport,
) -> Result<String, DataOpError> {
    let Request {
        shape,
        concept,
        entity,
        new,
        pairs,
        write,
        json,
    } = request;
    let verification = if write.dry_run {
        Verification::not_run()
    } else {
        Verification::from_read(verify(site, shape, concept, entity, pairs).await)
    };
    let before = outcome
        .response
        .revision_before
        .as_ref()
        .map(|revision| revision.tree.to_string());
    let after = outcome
        .response
        .revision_after
        .as_ref()
        .map(|revision| revision.tree.to_string());
    // Asserting what the branch already holds is idempotent: the commit
    // lands on the same tree. `claims` counts what was requested, so say
    // separately whether anything actually changed.
    let changed = outcome.committed && (before.is_none() || before != after);
    let push = sync.receipt();
    sync.warn_write();
    if json {
        return serde_json::to_string_pretty(&serde_json::json!({
            "schemaVersion": "tonk.assert.v1",
            "concept": concept,
            "entity": entity,
            "committed": outcome.committed,
            "changed": changed,
            "dryRun": write.dry_run,
            "claims": outcome.response.commits.claims,
            "revisionBefore": before,
            "revisionAfter": after,
            "verification": verification,
            "sync": push,
        }))
        .map(|text| format!("{text}\n"))
        .map_err(|error| DataOpError::Io(error.to_string()));
    }
    let mut out = if outcome.committed && !changed {
        let what = match new {
            false => format!("{entity} already has these values"),
            true => format!("an identical {concept} already exists"),
        };
        format!(
            "unchanged: {what}; nothing new was written\nentity: {}\nrevision: {} (unchanged)\n",
            entity,
            after.as_deref().unwrap_or("none")
        )
    } else if !new {
        format!(
            "{}\nclaims: {}\nrevision: {} -> {}\n",
            write.summarize(format_args!("updated {entity}")),
            outcome.response.commits.claims,
            before.as_deref().unwrap_or("none"),
            after.as_deref().unwrap_or("none")
        )
    } else {
        format!(
            "{}\n{}",
            write.summarize(format_args!("asserted {concept}")),
            outcome.stdout
        )
    };
    out.push_str(&format!(
        "verification: {} (local requested fields)\npush: {}\n",
        verification.status,
        push["push"].as_str().unwrap_or("unknown")
    ));
    if verification.status == "verified" && !write.quiet {
        out.push_str("current state:\n");
        out.push_str(&verification.notation);
    } else if verification.status != "verified" && verification.status != "not-run" {
        if let Some(error) = &verification.error {
            out.push_str(&format!("the read-back failed: {error}\n"));
        }
        out.push_str(&format!("The local write was saved; do not repeat it to verify. Inspect with: tonk show {concept} {entity}\n"));
    }
    Ok(out)
}

/// What is said of the command `concept` once it is sent.
pub(super) fn sent(
    concept: &str,
    write: WriteOptions,
    json: bool,
    outcome: eval::Outcome,
    sync: auto_sync::SyncReport,
) -> Result<String, DataOpError> {
    let push = sync.receipt();
    sync.warn_write();
    if json {
        let tree = |revision: &Option<dialog_corpus::Revision>| {
            revision.as_ref().map(|revision| revision.tree.to_string())
        };
        let response = &outcome.response;
        return serde_json::to_string_pretty(&serde_json::json!({
            "schemaVersion": "tonk.send.v1",
            "command": concept,
            "committed": outcome.committed,
            "dryRun": write.dry_run,
            "claims": response.commits.claims,
            "revisionBefore": tree(&response.revision_before),
            "revisionAfter": tree(&response.revision_after),
            "sync": push,
        }))
        .map(|text| format!("{text}\n"))
        .map_err(|error| DataOpError::Io(error.to_string()));
    }
    Ok(format!(
        "{}\n{}push: {}\n",
        write.summarize(format_args!("sent {concept}")),
        outcome.stdout,
        push["push"].as_str().unwrap_or("unknown")
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unsuccessful_readbacks_never_report_verification() {
        let empty = Verification::from_read(Ok((None, serde_json::json!([]), String::new())));
        assert_eq!(empty.status, "not-matched");
        let failed = Verification::from_read(Err(DataOpError::Read("read unavailable".into())));
        assert_eq!(failed.status, "failed");
        assert_eq!(failed.error.as_deref(), Some("read unavailable"));
        assert_eq!(Verification::not_run().status, "not-run");
    }
    #[dialog_common::test]
    async fn verification_queries_reject_wrong_or_missing_local_values() -> anyhow::Result<()> {
        use dialog_effects::storage::Directory;
        let tmp = tempfile::tempdir()?;
        let root = tmp.path().canonicalize()?;
        std::fs::create_dir_all(root.join("profile"))?;
        let config = crate::site::SiteConfig {
            profile_name: "verification-test".into(),
            profile_directory: Directory::At(root.join("profile").to_string_lossy().into_owned()),
            require_account: false,
            provision_account_spaces: false,
            account_store: crate::space::SpaceStore::at(root.join("state")),
        };
        let site = TonkSite::init_with(&root, config).await?;
        super::super::concept_add(
            &site,
            "task",
            &["title:text:one".into(), "done:boolean:one".into()],
            None,
            Default::default(),
        )
        .await?;
        eval::run_against_site(
            &site,
            eval::Source::Inline(
                "(assert (task:target :task/title \"Unchanged\" :task/done false))".into(),
            ),
            Default::default(),
        )
        .await?;
        let info = super::super::require_concept(&site, "task").await?;
        let wrong = Verification::from_read(
            verify(
                &site,
                &info.shape,
                "task",
                "task:target",
                &[("done".into(), "true".into())],
            )
            .await,
        );
        assert_eq!(wrong.status, "not-matched");
        let right = Verification::from_read(
            verify(
                &site,
                &info.shape,
                "task",
                "task:target",
                &[("done".into(), "false".into())],
            )
            .await,
        );
        assert_eq!(right.status, "verified");
        let missing = Verification::from_read(
            verify(
                &site,
                &info.shape,
                "task",
                "id:missing",
                &[("done".into(), "false".into())],
            )
            .await,
        );
        assert_eq!(missing.status, "not-matched");
        Ok(())
    }
}
