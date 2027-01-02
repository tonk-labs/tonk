//! Sync-route wire DTOs and sync-state classification.
//!
//! [`SyncState`]/[`classify`] are a pure, I/O-free comparison of a
//! branch's local head against its upstream head — they need only a
//! [`Revision`] from each side, no engine. They live here (not in
//! `tonk-schema`, which pulls the datalog engine) so the page can name
//! `SyncState` and even classify without linking the engine.
//! `tonk-schema` re-exports them for the native CLI and the worker.

use dialog_capability::Provider;
use dialog_capability::history::HistoryError;
use dialog_common::{ConditionalSync, Holds};
use dialog_corpus::history::{Context, context_in};
use dialog_corpus::{DialogCorpusError, Revision};
use dialog_effects::archive::Load as ArchiveLoad;
use dialog_effects::blob::Load as BlobLoad;
use dialog_repository::{Branch, Index, ResolveError};
use serde::{Deserialize, Serialize};
use std::sync::Arc;

/// How a branch's local head relates to its upstream head.
///
/// Serializes kebab-case (`no-upstream`, `synced`, `ahead`,
/// `behind`, `diverged`) so the wire shape reads the same as the
/// states the UI and `tonk status` render.
///
/// [`classify`] derives the four head-comparison states as a
/// [`Comparison`]; the configuration state `NoUpstream` is supplied
/// by the caller (which knows the branch's configuration) by
/// widening a `Comparison` through [`From`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SyncState {
    /// No upstream is configured for this branch. Supplied by the caller;
    /// never produced by [`classify`].
    NoUpstream,
    /// Local and upstream heads are identical — nothing to do.
    Synced,
    /// Local is strictly ahead: a push would fast-forward the upstream.
    Ahead,
    /// Local is strictly behind: a pull would fast-forward the local head.
    Behind,
    /// The two heads have diverged, or their relationship can't be proven
    /// from the heads alone. The safe fallback — a sync needs a merge.
    Diverged,
}

/// The relationship [`classify`] can prove between a branch's local and
/// upstream heads.
///
/// Exactly [`SyncState`] minus the configuration state `NoUpstream`, so
/// the classifier's return type matches what it can actually produce.
/// Callers widen into [`SyncState`] (adding `NoUpstream` when no upstream
/// is configured) via the [`From`] impl below.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Comparison {
    /// Local and upstream heads are identical.
    Synced,
    /// Local is strictly ahead by one proven commit.
    Ahead,
    /// Local is strictly behind by one proven commit.
    Behind,
    /// The relationship can't be proven from the two heads alone.
    Diverged,
}

impl From<Comparison> for SyncState {
    fn from(comparison: Comparison) -> Self {
        match comparison {
            Comparison::Synced => SyncState::Synced,
            Comparison::Ahead => SyncState::Ahead,
            Comparison::Behind => SyncState::Behind,
            Comparison::Diverged => SyncState::Diverged,
        }
    }
}

/// Classify `local` against `remote` from the two heads and their causal
/// contexts.
///
/// A head carries no context of its own since dialog 0.4.0-rc.4: the
/// caller resolves each through the branch
/// (`dialog_repository::Branch::head_context`), which reads it from the
/// branch's memo or the head's tree. It only reports a direction it can
/// *prove*:
///
/// - identical trees (including both heads absent) → [`Comparison::Synced`];
/// - one side absent and the other present → the present side leads;
/// - the local context includes the remote's → [`Comparison::Ahead`]
///   (local has observed everything the remote has, and more);
/// - the remote context includes the local's → [`Comparison::Behind`].
///
/// Anything else is [`Comparison::Diverged`]. The comparison rests on each
/// head's causal [`Context`](dialog_corpus::history::Context) — the
/// per-origin watermark of everything the revision has observed. Unlike the
/// old immediate-parent set, an included context proves the relationship
/// across arbitrary linear distance, so a branch many commits ahead of (or
/// behind) its upstream reads correctly, not conservatively as `Diverged`.
///
/// Two cases still fall back to `Diverged`:
///
/// - **No context.** A head whose context the caller could not resolve
///   (one minted before the history index existed, with no local
///   ancestry to walk) cannot be ordered, so such a pairing reads as
///   `Diverged` (a pull-then-push still reconciles it; only the label is
///   conservative).
/// - **Genuinely concurrent.** Neither context includes the other — the two
///   replicas each hold revisions the other lacks.
///
/// Reporting `Diverged` in these cases keeps the invariant that we never
/// claim a direction we can't back up from the heads alone.
pub fn classify(
    local: Option<&Revision>,
    local_context: Option<&Context>,
    remote: Option<&Revision>,
    remote_context: Option<&Context>,
) -> Comparison {
    match (local, remote) {
        (None, None) => Comparison::Synced,
        (Some(_), None) => Comparison::Ahead,
        (None, Some(_)) => Comparison::Behind,
        (Some(local), Some(remote)) => {
            if local.tree == remote.tree {
                return Comparison::Synced;
            }
            let (Some(local_ctx), Some(remote_ctx)) = (local_context, remote_context) else {
                // A head whose context could not be resolved cannot be
                // ordered against the other.
                return Comparison::Diverged;
            };
            let local_leads = local_ctx.includes(remote_ctx);
            let remote_leads = remote_ctx.includes(local_ctx);
            match (local_leads, remote_leads) {
                // Trees differ yet each observed all the other has: not a
                // relationship the heads can order, so stay conservative.
                (true, true) => Comparison::Diverged,
                (true, false) => Comparison::Ahead,
                (false, true) => Comparison::Behind,
                (false, false) => Comparison::Diverged,
            }
        }
    }
}

/// Whether `error` says a head was written by a newer release, in a format
/// this one would misread: it is at a format level past what this release
/// reads, or carries a critical format field this release does not know.
///
/// Dialog refuses such a head and leaves what is stored here as it was, so
/// the space goes on being read and written locally. Only an update of the
/// app syncs it again: trying again with this release cannot succeed.
///
/// Some layers keep only an error's words (dialog's `PeerError::State`,
/// tonk's own "acquire branch: …"), so an error that is not one of the types
/// is judged by [`says_newer_format`].
pub fn is_newer_format(error: &(dyn std::error::Error + 'static)) -> bool {
    let mut current = Some(error);
    while let Some(node) = current {
        if matches!(
            node.downcast_ref(),
            Some(DialogCorpusError::NewerFormat { .. } | DialogCorpusError::UnknownField { .. })
        ) || matches!(
            node.downcast_ref(),
            Some(ResolveError::NewerFormat { .. } | ResolveError::UnknownField { .. })
        ) || matches!(
            node.downcast_ref(),
            Some(HistoryError::NewerFormat { .. } | HistoryError::UnknownField { .. })
        ) || says_newer_format(&node.to_string())
        {
            return true;
        }
        current = node.source();
    }
    false
}

/// Whether `text` holds dialog's refusal of a head in a newer format.
///
/// For an error whose type was lost on the way. All of dialog's refusals of
/// such a head end in the same words, which a test holds to them.
pub fn says_newer_format(text: &str) -> bool {
    text.contains("upgrade dialog to read it")
}

/// [`classify`] over `local` and `remote` with their contexts resolved
/// through `branch` ([`head_context`]). Two heads over one tree, or a
/// side with no head, need no context and read nothing.
pub async fn compare_heads<Env>(
    branch: &Branch,
    local: Option<&Revision>,
    remote: Option<&Revision>,
    env: &Env,
) -> Result<Comparison, DialogCorpusError>
where
    Env: Provider<ArchiveLoad>
        + Provider<dialog_search_tree::nodes::Read<dialog_corpus::tree::CorpusNode>>
        + Provider<dialog_search_tree::nodes::Preload<dialog_corpus::tree::CorpusNode>>
        + Provider<dialog_search_tree::nodes::Write<dialog_corpus::tree::CorpusNode>>
        + Provider<BlobLoad>
        + Holds
        + ConditionalSync,
{
    // A fetch answers a head as the remote holds it. One this release cannot
    // read is not ahead, behind or diverged: nothing here can order it.
    if let Some(theirs) = remote {
        theirs.readable()?;
    }
    let (Some(ours), Some(theirs)) = (local, remote) else {
        return Ok(classify(local, None, remote, None));
    };
    if ours.tree == theirs.tree {
        return Ok(Comparison::Synced);
    }
    let local_context = head_context(branch, ours, env).await?;
    let remote_context = head_context(branch, theirs, env).await?;
    Ok(classify(
        local,
        Some(&local_context),
        remote,
        Some(&remote_context),
    ))
}

/// The full causal context of `head`, resolved as dialog's pull resolves
/// it: from the branch's memo when it holds it, else from the head when it
/// carries its context inline (a head minted before the context region),
/// else from the context region of the head's tree, read through `env`,
/// which hydrates a tree the upstream holds. A head minted before the
/// region with nothing inline is walked by ancestry, which has to be
/// local. Whatever is resolved is remembered under the head's version.
///
/// A head itself carries no context since dialog 0.4.0-rc.4
/// (dialog-db/dialog-db#625), so this is how a local head is ordered
/// against the one its upstream reports.
pub async fn head_context<Env>(
    branch: &Branch,
    head: &Revision,
    env: &Env,
) -> Result<Arc<Context>, DialogCorpusError>
where
    Env: Provider<ArchiveLoad>
        + Provider<dialog_search_tree::nodes::Read<dialog_corpus::tree::CorpusNode>>
        + Provider<dialog_search_tree::nodes::Preload<dialog_corpus::tree::CorpusNode>>
        + Provider<dialog_search_tree::nodes::Write<dialog_corpus::tree::CorpusNode>>
        + Provider<BlobLoad>
        + Holds
        + ConditionalSync,
{
    let contexts = branch.contexts();
    let version = head.version();
    if let Some(context) = contexts.cached(&version).await {
        return Ok(context);
    }
    let context = match head.inline_context() {
        Some(context) => Arc::new(context.clone()),
        None if head.region => {
            let tree = Index::at(branch.archive().index(), (*head.tree.hash()).into());
            let region = context_in(&tree, &env).await?;
            Arc::new(head.context_from_region(region)?)
        }
        None => contexts.context_of(&version, &branch.history(env)).await?,
    };
    contexts.insert(version, context.clone());
    Ok(context)
}

/// Why a successful sync operation returned.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SyncDisposition {
    /// Reconciliation ran to completion.
    #[default]
    Completed,
    /// Deliberately skipped because the browser is offline.
    Offline,
    /// Deliberately skipped because synchronization is paused.
    Paused,
}

/// Response for successful sync operations.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SyncResponse {
    /// Compatibility field; successful responses always serialize `true`.
    pub success: bool,
    /// Whether reconciliation completed or was deliberately skipped.
    #[serde(default)]
    pub disposition: SyncDisposition,
    /// Local branch revision *before* the sync ran. `None` when
    /// the branch had no commits at the start.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before: Option<Revision>,
    /// Local branch revision *after* the sync. `None` when the
    /// branch still has no commits, or when the operation failed
    /// before producing one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after: Option<Revision>,
    /// Legacy field accepted during rollout; new successful responses omit it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Sync-state of a branch relative to its upstream.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SyncStatusResponse {
    /// How the local head relates to the upstream head.
    pub state: SyncState,
    /// Local branch revision, or `null` if it has no commits.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local: Option<Revision>,
    /// Upstream branch revision as last fetched, or `null` if the
    /// upstream has no commits (or none is configured).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote: Option<Revision>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use dialog_corpus::history::{Context, Edition, Origin, Version};
    use dialog_corpus::{Entity, TreeReference};

    #[cfg(target_arch = "wasm32")]
    use wasm_bindgen_test::wasm_bindgen_test_configure;
    #[cfg(target_arch = "wasm32")]
    wasm_bindgen_test_configure!(run_in_browser);

    fn tree(byte: u8) -> TreeReference {
        TreeReference::from([byte; 32])
    }

    fn origin(byte: u8) -> Origin {
        Origin([byte; 32])
    }

    /// A context that has observed each origin's chain up to the given
    /// edition (one `record` per edition, so the revision count matches
    /// the depth). Passing `&[(origin, depth)]` builds the per-origin
    /// watermark map `classify` compares.
    fn context(watermarks: &[(Origin, u64)]) -> Context {
        let mut ctx = Context::new();
        for (origin, depth) in watermarks {
            for edition in 1..=*depth {
                ctx.record(Version::new(*origin, Edition::new(edition)));
            }
        }
        ctx
    }

    fn branch() -> Entity {
        "did:key:test".parse().unwrap()
    }

    /// A revision with the given head tree, beside its causal context.
    fn rev(head: TreeReference, context: Context) -> (Revision, Context) {
        let revision = Revision::new(head, branch(), "did:key:test".parse().unwrap());
        (revision, context)
    }

    /// `classify` over two heads with contexts.
    fn compare(local: &(Revision, Context), remote: &(Revision, Context)) -> Comparison {
        classify(
            Some(&local.0),
            Some(&local.1),
            Some(&remote.0),
            Some(&remote.1),
        )
    }

    /// A revision minted before the history index existed: no context.
    fn contextless(head: TreeReference) -> Revision {
        Revision::new(head, branch(), "did:key:test".parse().unwrap())
    }

    #[dialog_common::test]
    fn it_is_synced_when_heads_match() {
        let local = rev(tree(1), context(&[(origin(0), 1)]));
        let remote = rev(tree(1), context(&[(origin(0), 1)]));
        assert_eq!(compare(&local, &remote), Comparison::Synced);
    }

    #[dialog_common::test]
    fn it_is_synced_when_both_heads_are_absent() {
        assert_eq!(classify(None, None, None, None), Comparison::Synced);
    }

    #[dialog_common::test]
    fn it_is_ahead_when_remote_is_absent() {
        let local = rev(tree(1), context(&[(origin(0), 1)]));
        assert_eq!(
            classify(Some(&local.0), Some(&local.1), None, None),
            Comparison::Ahead
        );
    }

    #[dialog_common::test]
    fn it_is_behind_when_local_is_absent() {
        let remote = rev(tree(1), context(&[(origin(0), 1)]));
        assert_eq!(
            classify(None, None, Some(&remote.0), Some(&remote.1)),
            Comparison::Behind
        );
    }

    #[dialog_common::test]
    fn it_is_ahead_when_local_context_includes_remote() {
        // Same origin, local one edition deeper: local has observed
        // everything remote has, and more.
        let remote = rev(tree(1), context(&[(origin(0), 1)]));
        let local = rev(tree(2), context(&[(origin(0), 2)]));
        assert_eq!(compare(&local, &remote), Comparison::Ahead);
    }

    #[dialog_common::test]
    fn it_is_behind_when_remote_context_includes_local() {
        let local = rev(tree(1), context(&[(origin(0), 1)]));
        let remote = rev(tree(2), context(&[(origin(0), 2)]));
        assert_eq!(compare(&local, &remote), Comparison::Behind);
    }

    #[dialog_common::test]
    fn it_is_diverged_when_contexts_are_concurrent() {
        // Each side holds a revision from an origin the other lacks:
        // neither context includes the other.
        let local = rev(tree(1), context(&[(origin(1), 1)]));
        let remote = rev(tree(2), context(&[(origin(2), 1)]));
        assert_eq!(compare(&local, &remote), Comparison::Diverged);
    }

    #[dialog_common::test]
    fn it_is_ahead_across_a_multi_commit_lead() {
        // The context proves ahead/behind across arbitrary linear
        // distance — a branch several commits ahead reads as Ahead, not
        // conservatively as Diverged the way the old parent-set check did.
        let remote = rev(tree(1), context(&[(origin(0), 1)]));
        let local = rev(tree(3), context(&[(origin(0), 5)]));
        assert_eq!(compare(&local, &remote), Comparison::Ahead);
    }

    #[dialog_common::test]
    fn it_is_diverged_when_a_head_carries_no_context() {
        // A pre-history-index head can't be ordered from the head alone.
        let remote = contextless(tree(1));
        let local = rev(tree(2), context(&[(origin(0), 2)]));
        assert_eq!(
            classify(Some(&local.0), Some(&local.1), Some(&remote), None),
            Comparison::Diverged
        );
    }

    #[dialog_common::test]
    fn it_tells_a_newer_format_from_every_other_failure() {
        use dialog_repository::{FetchRemoteBranchError, LoadBranchError, PullError, PushError};

        let newer = || DialogCorpusError::NewerFormat {
            level: 1,
            reads_up_to: 0,
        };
        assert!(is_newer_format(&PullError::from(newer())));
        assert!(is_newer_format(&PushError::from(newer())));
        assert!(is_newer_format(&PullError::from(
            DialogCorpusError::UnknownField { code: 7 }
        )));
        assert!(is_newer_format(&LoadBranchError::from(
            ResolveError::NewerFormat {
                level: 1,
                reads_up_to: 0,
            }
        )));

        assert!(!is_newer_format(&PullError::from(
            FetchRemoteBranchError::Resolve(ResolveError::Io(std::io::Error::other(
                "connection refused"
            )))
        )));
        assert!(!is_newer_format(&PullError::from(
            DialogCorpusError::InvalidSignature("mismatch".to_owned())
        )));
    }

    #[dialog_common::test]
    fn it_widens_each_comparison_into_the_matching_sync_state() {
        assert_eq!(SyncState::from(Comparison::Synced), SyncState::Synced);
        assert_eq!(SyncState::from(Comparison::Ahead), SyncState::Ahead);
        assert_eq!(SyncState::from(Comparison::Behind), SyncState::Behind);
        assert_eq!(SyncState::from(Comparison::Diverged), SyncState::Diverged);
    }

    #[dialog_common::test]
    fn it_serializes_success_dispositions_in_kebab_case() {
        let response = SyncResponse {
            success: true,
            disposition: SyncDisposition::Offline,
            before: None,
            after: None,
            error: None,
        };
        let json = serde_json::to_value(response).unwrap();
        assert_eq!(json["success"], true);
        assert_eq!(json["disposition"], "offline");
        assert!(json.get("error").is_none());
    }

    #[dialog_common::test]
    fn it_serializes_states_kebab_case() {
        // The UI badges and `tonk status` read these exact strings.
        let cases = [
            (SyncState::NoUpstream, "\"no-upstream\""),
            (SyncState::Synced, "\"synced\""),
            (SyncState::Ahead, "\"ahead\""),
            (SyncState::Behind, "\"behind\""),
            (SyncState::Diverged, "\"diverged\""),
        ];
        for (state, expected) in cases {
            assert_eq!(serde_json::to_string(&state).unwrap(), expected);
        }
    }

    /// Every one of dialog's refusals is known by its words, for the layers
    /// that keep only those. A release that words one differently fails here.
    #[dialog_common::test]
    fn it_knows_a_newer_format_by_its_words() {
        let (level, reads_up_to, code) = (1, 0, 7);
        for refusal in [
            HistoryError::NewerFormat { level, reads_up_to }.to_string(),
            HistoryError::UnknownField { code }.to_string(),
            DialogCorpusError::NewerFormat { level, reads_up_to }.to_string(),
            DialogCorpusError::UnknownField { code }.to_string(),
            ResolveError::NewerFormat { level, reads_up_to }.to_string(),
            ResolveError::UnknownField { code }.to_string(),
        ] {
            assert!(says_newer_format(&refusal), "{refusal}");
            let kept = std::io::Error::other(format!("State error: {refusal}"));
            assert!(is_newer_format(&kept), "{kept}");
        }
        assert!(!says_newer_format(
            "State error: the storage is unavailable"
        ));
    }
}
