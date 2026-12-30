use dialog_query::EvaluationError;
use dialog_repository::{CommitError, PullError, PushError};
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
    /// What an earlier release stored has to move, and this program was told
    /// not to ([`Libraries::held`](crate::Libraries::held)). Nothing was
    /// written.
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
