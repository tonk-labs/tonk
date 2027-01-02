use dialog_query::EvaluationError;
use dialog_repository::{CommitError, PullError, PushError, ResolveError};
use thiserror::Error;

/// Errors surfaced by the reactor's chain effects. Consumers map
/// these into their own error envelope (e.g. the worker's
/// `TonkWorkerError`).
#[derive(Debug, Error)]
#[allow(missing_docs)]
pub enum ReactorError {
    /// This reactor has terminally shut down and cannot open another
    /// subscription.
    #[error("reactor is shut down")]
    Shutdown,
    /// The named repository couldn't be loaded from the profile.
    #[error("repository {repo:?} not found: {reason}")]
    RepositoryNotFound { repo: String, reason: String },
    /// The named branch couldn't be opened on the repository.
    #[error("branch {branch:?} on repository {repo:?} not found: {reason}")]
    BranchNotFound {
        repo: String,
        branch: String,
        reason: String,
    },
    /// The named branch is here, moved by a newer release to a format this
    /// one cannot read. Told from [`Self::BranchNotFound`], which a query
    /// answers with no rows: this branch has rows, and an empty answer would
    /// say its data is gone.
    #[error("branch {branch:?} on repository {repo:?} cannot be opened: {source}")]
    NewerFormat {
        repo: String,
        branch: String,
        source: ResolveError,
    },
    /// A query against the branch failed.
    #[error("query failed: {0:?}")]
    QueryFailed(#[from] EvaluationError),
    /// A commit against the branch failed.
    #[error("commit failed: {0}")]
    Commit(#[from] CommitError),
    /// A pull from upstream failed.
    #[error("pull failed: {0}")]
    Pull(#[from] PullError),
    /// Materializing a pulled revision locally failed.
    #[error("download failed: {0}")]
    Download(#[from] dialog_repository::DownloadError),
    /// A pull prepared a head whose root block this replica neither holds
    /// nor can fetch, so the head was left where it was.
    #[error(
        "pull of {branch:?} left the head in place: its new root {root} could not be read: {reason}"
    )]
    UnreadableHead {
        branch: String,
        root: String,
        reason: String,
    },
    /// A push to upstream failed.
    #[error("push failed: {0}")]
    Push(#[from] PushError),
    /// What an earlier release stored has to move, and its server has not
    /// been reached, which comes first: moved without it, the branch would
    /// bring back what another device deleted. Nothing was written.
    #[error("it has to connect once to finish an update, and could not: {reason}")]
    Waits {
        /// Why the server was not reached.
        reason: String,
        /// Whether it is this device's access that is missing, for now: the
        /// person may have to sign in, or the proof has still to come.
        refused: bool,
    },
    /// What an earlier release stored is moved, and its server is being sent
    /// that, which takes long ([`BranchState::sends_slowly`]). It goes on.
    ///
    /// [`BranchState::sends_slowly`]: crate::BranchState::sends_slowly
    #[error("it is finishing an update, which is still being sent")]
    Sending,
    /// What an earlier release stored has to move, its server has to take
    /// that, and the person paused the branch: they are asked first
    /// ([`BranchState::send_paused`](crate::BranchState::send_paused)).
    /// Nothing was written.
    #[error("its sync is paused, and to finish an update it has to send once")]
    Paused,
    /// A write to a branch that is there to be read only: what a space an
    /// earlier release wrote is shown from while it can't be moved
    /// ([`BranchReference::read_aside`](crate::BranchReference::read_aside)).
    #[error(
        "this space can only be read here for now: it has to be migrated, or its update finished"
    )]
    ReadOnly,
    /// The branch keeps what a space was before it was migrated, and is not
    /// migrated itself ([`is_kept`](crate::is_kept)).
    #[error(
        "branch '{branch}' keeps this space as it was before it was migrated, and an earlier release opens it"
    )]
    Kept {
        /// The branch.
        branch: String,
    },
    /// What an earlier release stored has to move, and its person has not
    /// asked for it ([`crate::trial`]). Nothing was written.
    #[error("{reason}")]
    Held {
        /// Why, and what a person can do.
        reason: String,
    },
    /// Moving what an earlier release stored to this release's shape
    /// failed.
    #[error("upgrade failed: {reason}")]
    Upgrade {
        /// Why the upgrade failed.
        reason: String,
    },
}

impl ReactorError {
    /// What opening `branch` of `repo` failed with.
    pub(crate) fn unopened(repo: &str, branch: &str, error: ResolveError) -> Self {
        let (repo, branch) = (repo.to_owned(), branch.to_owned());
        match error {
            source @ (ResolveError::NewerFormat { .. } | ResolveError::UnknownField { .. }) => {
                Self::NewerFormat {
                    repo,
                    branch,
                    source,
                }
            }
            error => Self::BranchNotFound {
                repo,
                branch,
                reason: error.to_string(),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_arch = "wasm32")]
    wasm_bindgen_test::wasm_bindgen_test_configure!(run_in_dedicated_worker);

    #[dialog_common::test]
    fn it_does_not_call_a_branch_in_a_newer_format_missing() {
        for error in [
            ResolveError::NewerFormat {
                level: 1,
                reads_up_to: 0,
            },
            ResolveError::UnknownField { code: 7 },
        ] {
            let error = ReactorError::unopened("space", "main", error);
            assert!(matches!(error, ReactorError::NewerFormat { .. }), "{error}");
        }
        let error = ReactorError::unopened("space", "main", ResolveError::Storage("gone".into()));
        assert!(
            matches!(error, ReactorError::BranchNotFound { .. }),
            "{error}"
        );
    }
}
