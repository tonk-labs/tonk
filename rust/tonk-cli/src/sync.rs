//! `tonk push` / `tonk pull` — fast-forward sync between
//! the active branch and its configured upstream.
//!
//! Wraps dialog's `Branch::push()` / `Branch::pull()` with a
//! tonk-flavored error type that surfaces the
//! upstream-not-configured and non-fast-forward cases as
//! actionable messages. No subscription bookkeeping (tonk has
//! no SSE clients), so this skips the reactor wrapper the
//! worker uses.

use dialog_capability::AuthorizeError;
use dialog_repository::{
    Branch, FetchError, PullError, PushError, Revision, TreeReference, Upstream,
};
use thiserror::Error;
use tonk_account::before;
use tonk_schema::SyncState;
use tonk_worker_api::{compare_heads, is_newer_format, says_newer_format};

use crate::ExitCode;
use crate::site::TonkSite;

/// Result of a successful push or pull.
#[derive(Debug, Clone)]
pub struct SyncOutcome {
    /// Local branch revision before the operation.
    pub before: Option<Revision>,
    /// Local branch revision after the operation. Equals
    /// [`Self::before`] for push (push doesn't move local).
    /// May advance for pull.
    pub after: Option<Revision>,
    /// True when the operation moved the *relevant* side
    /// forward — the upstream for push, the local branch for
    /// pull. Lets the caller print "pushed" / "nothing to push"
    /// without comparing revisions itself.
    pub advanced: bool,
}

/// The local branch's relationship to its upstream and current tree hash.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncStatus {
    /// How the local and upstream heads compare.
    pub state: SyncState,
    /// The local branch's current tree root, when it has a revision.
    pub hash: Option<TreeReference>,
}

/// Failure modes for [`push`] / [`pull`].
#[derive(Debug, Error)]
pub enum SyncError {
    /// `branch.upstream()` returned `None` — the local branch
    /// has no upstream linkage. The caller should set one with
    /// `tonk remote set-upstream`.
    #[error(
        "branch '{branch}' has no upstream configured; \
         set one with `tonk remote set-upstream <name>`"
    )]
    UpstreamNotConfigured {
        /// Name of the local branch missing an upstream.
        branch: String,
    },
    /// Push refused because upstream advanced since the last
    /// sync. Caller should pull and retry.
    #[error(
        "non-fast-forward push: upstream has moved since last \
         sync; run `tonk pull` and try again"
    )]
    NonFastForward,
    /// A pull or push met a rival head on the upstream: another replica
    /// writing with this branch's key built on the same head and minted
    /// the same version over another tree (dialog-db/dialog-db#705).
    /// Neither side can merge the other without dropping a write, and
    /// nothing was written. Pulling does not recover it.
    #[error(
        "branch '{branch}' has a rival head on the upstream: another replica writing as this \
         one minted the same version over another tree; one key must not write from two \
         replicas at once. To recover, pull the upstream into a replica that has not written \
         and write again there"
    )]
    RivalWriter {
        /// Name of the local branch whose sync was refused.
        branch: String,
    },
    /// The access service refused the authority this device presented.
    ///
    /// This is the only place enforcement is real: possession of a replica
    /// is not permission to sync it, and the service decides against the
    /// space's own delegation chain. Kept distinct from [`Self::Io`] so the
    /// caller can compose copy naming the fix — which differs by whether the
    /// space belongs to the signed-in account — while the reason the service
    /// actually gave stays on the error for anyone who just prints it.
    #[error("the access service rejected this device's authority: {reason}")]
    Rejected {
        /// The access decision, as the service stated it.
        reason: String,
        /// Definitive withdrawal/lapse, retained as a type for delivery recovery.
        permanent: Option<PermanentRejection>,
    },
    /// The upstream holds a head a newer version of tonk wrote, in a format
    /// this one cannot read. Nothing here was changed: the space goes on
    /// being read and written locally. No retry helps, only an update.
    #[error(
        "this space was moved by a newer version of tonk, so this version can no longer sync it; \
         run `tonk update`, then `tonk push`. What is here can still be read, and changes made \
         here are kept until that push sends them"
    )]
    NewerFormat,
    /// The local deadline expired before one remote phase answered.
    ///
    /// Cancellation ends this process's wait but cannot prove whether the
    /// remote accepted a request whose response was lost. Keeping phase,
    /// target, and uncertainty typed prevents callers from reporting a plain
    /// transport failure or suggesting a blind mutation replay.
    #[error(
        "{operation} to {target} timed out after {seconds} seconds; \
         the remote outcome may be unknown"
    )]
    Timeout {
        /// Exact repository phase that expired.
        operation: String,
        /// Configured upstream branch targeted by the phase.
        target: String,
        /// Whole seconds allowed for the phase.
        seconds: u64,
    },
    /// Anything else — network, storage, decode. Surfaced
    /// verbatim so the caller can pick the underlying message
    /// up in stderr.
    #[error("{0}")]
    Io(String),
}

/// Decisions that permanently prevent this exact grant delivery from installing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PermanentRejection {
    /// The authority has passed its signed deadline.
    Expired,
    /// The service verified a standard UCAN revocation.
    Revoked,
}

impl crate::Coded for SyncError {
    /// CLI exit code for this failure mode.
    fn exit_code(&self) -> ExitCode {
        match self {
            SyncError::UpstreamNotConfigured { .. }
            | SyncError::Io(_)
            | SyncError::Rejected { .. }
            | SyncError::NewerFormat
            | SyncError::Timeout { .. } => ExitCode::IoError,
            SyncError::NonFastForward | SyncError::RivalWriter { .. } => ExitCode::CommitError,
        }
    }
}

/// The access decision behind a failure, when there is one.
///
/// The reason travels as a typed `AuthorizeError` from the responder up
/// through dialog's layered errors, so this reads the type rather than
/// matching on rendered text — what a responder says is not a stable API.
///
/// Three of those variants are explicitly *not* decisions: the service could
/// not answer, or could not read what it was sent. Reporting them as denials
/// would tell someone their authority was refused when nothing was refused,
/// and stop them where a retry is the right move.
fn rejection(
    error: &(dyn std::error::Error + 'static),
) -> Option<(String, Option<PermanentRejection>)> {
    let mut current = Some(error);
    while let Some(error) = current {
        if let Some(reason) = authorization(error)
            && !matches!(
                reason,
                AuthorizeError::Unavailable { .. }
                    | AuthorizeError::UnavailableProof { .. }
                    | AuthorizeError::Malformed { .. }
            )
        {
            let permanent = match reason {
                AuthorizeError::Expired { .. } => Some(PermanentRejection::Expired),
                AuthorizeError::Revoked { .. } => Some(PermanentRejection::Revoked),
                _ => None,
            };
            return Some((reason.to_string(), permanent));
        }
        current = error.source();
    }
    None
}

/// The access decision one link of the chain carries, if it is one.
///
/// Each wrapper below holds its `AuthorizeError` in an `#[error(transparent)]`
/// variant, which forwards `source()` past itself — so the decision is never
/// reachable by walking sources alone, and every wrapper that can hold one
/// has to be named. A wrapper not listed here degrades to a plain I/O
/// failure, which is what an unrecognized failure honestly is.
fn authorization<'a>(error: &'a (dyn std::error::Error + 'static)) -> Option<&'a AuthorizeError> {
    use dialog_effects::archive::ArchiveError;
    use dialog_effects::blob::BlobError;
    use dialog_effects::memory::MemoryError;
    use dialog_repository::{PublishError, ResolveError};
    use dialog_storage::DialogStorageError;

    if let Some(reason) = error.downcast_ref::<AuthorizeError>() {
        return Some(reason);
    }
    if let Some(ResolveError::Authorization(reason)) = error.downcast_ref::<ResolveError>() {
        return Some(reason);
    }
    if let Some(PublishError::Authorization(reason)) = error.downcast_ref::<PublishError>() {
        return Some(reason);
    }
    if let Some(ArchiveError::Authorization(reason)) = error.downcast_ref::<ArchiveError>() {
        return Some(reason);
    }
    if let Some(BlobError::Authorization(reason)) = error.downcast_ref::<BlobError>() {
        return Some(reason);
    }
    if let Some(MemoryError::Authorization(reason)) = error.downcast_ref::<MemoryError>() {
        return Some(reason);
    }
    if let Some(DialogStorageError::Authorization(reason)) =
        error.downcast_ref::<DialogStorageError>()
    {
        return Some(reason);
    }
    None
}

/// Push the site's active branch to its upstream.
///
/// `OK(outcome)` always means the operation completed; consult
/// `outcome.advanced` to learn whether anything actually went
/// over the wire.
pub async fn push(site: &TonkSite) -> Result<SyncOutcome, SyncError> {
    match push_once(site).await {
        Err(SyncError::NewerFormat) if follows_kept(site).await => push_once(site).await,
        done => done,
    }
}

async fn push_once(site: &TonkSite) -> Result<SyncOutcome, SyncError> {
    let session = site
        .branch()
        .await
        .map_err(|e| SyncError::Io(format!("acquire branch: {e}")))?;
    let branch = session.handle();
    let before = branch.revision();
    let upstream_after = run_remote(
        "push active branch",
        upstream_target(branch),
        branch.push().perform(&site.operator),
        map_push_error,
    )
    .await?;
    let meta = site
        .repository
        .branch(crate::remote::META_BRANCH)
        .open()
        .perform(&site.operator)
        .await
        .map_err(|error| SyncError::Io(format!("open meta branch: {error}")))?;
    if tonk_account::peer::upstream(&meta).is_some() {
        run_remote(
            "push metadata",
            upstream_target(&meta),
            meta.push().perform(&site.operator),
            map_push_error,
        )
        .await?;
    }
    Ok(SyncOutcome {
        before: before.clone(),
        after: before,
        advanced: upstream_after.is_some(),
    })
}

/// Re-read the active branch's head into the handle every command on this
/// site shares, waiting for the branch's turn to read it.
///
/// A refresh reads the stored head, then replaces the handle's cached one
/// with it. Without the turn, a writer can publish between the two, and the
/// refresh puts the head it read before that write back into the handle:
/// queries, which read the handle as it is, then miss the write until
/// something refreshes it again. Under the turn no local writer publishes.
pub async fn refresh_shared(site: &TonkSite, branch: &Branch) -> Result<(), SyncError> {
    let _turn = site
        .active_turn()
        .await
        .map_err(|e| SyncError::Io(format!("{e:#}")))?;
    refresh(site, branch).await
}

/// [`refresh_shared`] for background sync, which must not wait on a
/// writer: while one holds the branch's turn the refresh is skipped. The
/// writer refreshes the handle itself and publishes through it, and a
/// pull prepared over the head it had loses the swap and runs again.
pub async fn refresh_unless_writing(site: &TonkSite, branch: &Branch) -> Result<(), SyncError> {
    let name = crate::branches::active_name(site)
        .await
        .map_err(|e| SyncError::Io(format!("{e:#}")))?;
    let turn = crate::queue::try_take(&site.root, &name)
        .map_err(|e| SyncError::Io(format!("failed to check branch '{name}' for a writer: {e}")))?;
    match turn {
        Some(_turn) => refresh(site, branch).await,
        None => Ok(()),
    }
}

async fn refresh(site: &TonkSite, branch: &Branch) -> Result<(), SyncError> {
    branch
        .refresh(&site.operator)
        .await
        .map_err(|e| SyncError::Io(format!("refresh branch: {e}")))
}

/// Pull from the site's upstream into the active branch.
///
/// The fetch, the rebase of local changes onto what was fetched, and the
/// download all run with no turn held, so local writers keep committing
/// while a pull talks to the remote. Reading the head takes the branch's
/// turn when no writer holds it ([`refresh_unless_writing`]), and the swap
/// of the head waits for it: the swap publishes the merged head if the head is still the
/// one the merge was made on, and when a writer moved it in between, the
/// pull is prepared again over the head that writer left.
pub async fn pull(site: &TonkSite) -> Result<SyncOutcome, SyncError> {
    match pull_once(site).await {
        Err(SyncError::NewerFormat) if follows_kept(site).await => pull_once(site).await,
        done => done,
    }
}

async fn pull_once(site: &TonkSite) -> Result<SyncOutcome, SyncError> {
    let session = site
        .branch()
        .await
        .map_err(|e| SyncError::Io(format!("acquire branch: {e}")))?;
    let branch = session.handle();
    let mut attempt = 0;
    let (before, merged) = loop {
        attempt += 1;
        refresh_unless_writing(site, branch).await?;
        let before = branch.revision();
        let prepared = run_remote(
            "pull active branch",
            upstream_target(branch),
            branch
                .pull(dialog_repository::Download::MinimalRanges)
                .prepare(&site.operator),
            map_pull_error,
        )
        .await?;
        let turn = site
            .active_turn()
            .await
            .map_err(|e| SyncError::Io(format!("{e:#}")))?;
        match prepared.commit(&site.operator).await {
            Ok(merged) => break (before, merged),
            Err(error) if attempt < crate::queue::OUTSIDE_ATTEMPTS && lost_swap(&error) => {
                drop(turn);
                tokio::time::sleep(crate::queue::backoff(attempt)).await;
            }
            Err(error) => return Err(map_pull_error(error)),
        }
    };
    let meta = site
        .repository
        .branch(crate::remote::META_BRANCH)
        .open()
        .perform(&site.operator)
        .await
        .map_err(|error| SyncError::Io(format!("open meta branch: {error}")))?;
    if tonk_account::peer::upstream(&meta).is_some() {
        let mut attempt = 0;
        loop {
            attempt += 1;
            meta.refresh(&site.operator)
                .await
                .map_err(|e| SyncError::Io(format!("refresh meta branch: {e}")))?;
            let prepared = run_remote(
                "pull metadata",
                upstream_target(&meta),
                meta.pull(dialog_repository::Download::MinimalRanges)
                    .prepare(&site.operator),
                map_pull_error,
            )
            .await?;
            let turn = site
                .turn(crate::remote::META_BRANCH)
                .await
                .map_err(|e| SyncError::Io(format!("failed to wait for the meta branch: {e}")))?;
            match prepared.commit(&site.operator).await {
                Ok(_) => break,
                Err(error) if attempt < crate::queue::OUTSIDE_ATTEMPTS && lost_swap(&error) => {
                    drop(turn);
                    tokio::time::sleep(crate::queue::backoff(attempt)).await;
                }
                Err(error) => return Err(map_pull_error(error)),
            }
        }
    }
    let after = branch.revision();
    Ok(SyncOutcome {
        before,
        after,
        // dialog returns `Some` when it merged, `None` when the
        // upstream had nothing new — that's our "advanced"
        // signal, more reliable than revision comparison.
        advanced: merged.is_some(),
    })
}

/// Whether a pull's swap lost to a writer that moved the head after the
/// merge was prepared, so preparing it again over the new head can land it.
fn lost_swap(error: &PullError) -> bool {
    use dialog_repository::PublishError;
    match error {
        PullError::Publish(PublishError::VersionMismatch { .. }) => true,
        other => {
            let message = other.to_string();
            message.contains("Version mismatch") || message.contains(".lock held")
        }
    }
}

/// Classify the site's active branch against its upstream without
/// mutating local state.
///
/// Reads the local head, fetches the upstream head read-only, and
/// runs the shared classifier. A branch with no upstream is
/// [`SyncState::NoUpstream`] — not an error — so `tonk status`
/// always has something to print.
pub async fn status(site: &TonkSite) -> Result<SyncState, SyncError> {
    Ok(status_with_hash(site).await?.state)
}

/// Classify the site's sync state and retain its current local tree hash.
pub async fn status_with_hash(site: &TonkSite) -> Result<SyncStatus, SyncError> {
    match status_with_hash_once(site).await {
        Err(SyncError::NewerFormat) if follows_kept(site).await => {
            status_with_hash_once(site).await
        }
        done => done,
    }
}

async fn status_with_hash_once(site: &TonkSite) -> Result<SyncStatus, SyncError> {
    let session = site
        .branch()
        .await
        .map_err(|e| SyncError::Io(format!("acquire branch: {e}")))?;
    let branch = session.handle();
    let local = branch.revision();
    let hash = local.as_ref().map(|revision| revision.tree.clone());
    if tonk_account::peer::upstream(branch).is_none() {
        return Ok(SyncStatus {
            state: SyncState::NoUpstream,
            hash,
        });
    }
    let remote = run_remote(
        "fetch status",
        upstream_target(branch),
        branch.fetch().perform(&site.operator),
        map_fetch_error,
    )
    .await?;
    let remote = remote
        .into_iter()
        .next()
        .and_then(|fetched| fetched.revision);
    let comparison = compare_heads(branch, local.as_ref(), remote.as_ref(), &site.operator)
        .await
        .map_err(|e| {
            if is_newer_format(&e) {
                SyncError::NewerFormat
            } else {
                SyncError::Io(format!("resolve the heads' contexts: {e}"))
            }
        })?;
    Ok(SyncStatus {
        state: comparison.into(),
        hash,
    })
}

/// What to tell someone whose sync the access service refused.
///
/// The CLI never pre-judges a sync — it relays the boundary's answer — but
/// the likeliest fix differs by state, so the copy is composed from the
/// roster the replica already holds. A device the roster already names, as
/// owner or as member, has had its authority refused rather than its identity
/// mistaken, so the message points at the device list. A device the roster
/// does not name, in a space that names some other founder, is most likely
/// signed into the wrong account, and the message leads with signing in.
///
/// `reason` is the service's own words, carried through verbatim on its own
/// line. The guidance either side of it is this CLI's inference from local
/// state and can be wrong; the reason is the only part of the message that
/// came from the boundary that actually said no, and it is what a bug report
/// needs.
pub async fn rejection_report(site: &TonkSite, name: &str, reason: &str) -> String {
    if site.is_scoped() {
        return format!(
            "could not sync '{name}': this connection's authority was refused\nthe access service said: {reason}\nrequest a new agent invite if access expired or was revoked; downloaded data and local edits are retained"
        );
    }
    let said = format!("the access service said: {reason}");
    let roster = crate::inventory::read_roster(site).await.ok();
    let identity = crate::site::Identity::of(site).await.ok();
    let signed_in = identity
        .as_ref()
        .and_then(|identity| identity.account())
        .map(str::to_owned);
    // Signing in is only the fix for a device the space has never heard of.
    // A device that holds a roster row of its own — under any identity it
    // has, so a signed-out member still counts — is somebody this space
    // already knows, and what changed is its authority, not who is signed
    // in. Telling a member to go sign into the owner's account would send
    // them somewhere they cannot go.
    let listed = match (&roster, &identity) {
        (Some(roster), Some(identity)) => identity.dids().any(|did| roster.row_for(did).is_some()),
        _ => false,
    };
    let owner = roster.and_then(|roster| roster.founder().cloned());
    let Some(owner) = owner.filter(|_| !listed) else {
        return format!(
            "could not sync '{name}': the access service rejected this device's \
             authority\n{said}\nthis device may have been revoked; check \
             account settings in Tonk, or ask a member for a new scoped invite \
             and import it with `tonk join <URL>`"
        );
    };
    // Both roots appear in one sentence, so they are abbreviated against
    // each other: two identical-looking prefixes would leave the reader
    // unable to tell whose account is whose.
    let length = crate::inventory::abbreviation_length(
        std::iter::once(owner.did.as_str()).chain(signed_in.as_deref()),
    );
    let you = match &signed_in {
        Some(root) => format!(
            "you are signed in as {}",
            crate::inventory::describe(root, None, length)
        ),
        None => "you are not signed in".to_owned(),
    };
    format!(
        "could not sync '{name}': this device holds no authority its access \
         service accepts\n{said}\n'{name}' is owned by {owner}; {you}. ask a member \
         for a scoped invite in Tonk and import it with `tonk join <URL>`",
        owner = crate::inventory::describe(&owner.did, owner.name.as_deref(), length),
    )
}

/// Read the local branch without touching the network.
///
/// Kept for local-only callers that need orientation without a fetch.
/// wait on a round trip to answer. Without a fetch there is no upstream
/// head to classify against — dialog caches none — so this reports the
/// one thing it can know locally: whether an upstream is configured at
/// all. The `not-fetched` state says so rather than implying `synced`.
pub async fn status_offline(site: &TonkSite) -> Result<crate::context::SyncContext, SyncError> {
    let session = site
        .branch()
        .await
        .map_err(|e| SyncError::Io(format!("acquire branch: {e}")))?;
    let branch = session.handle();
    let hash = branch.revision().map(|revision| revision.tree.to_string());
    Ok(crate::context::SyncContext::offline(
        tonk_account::peer::upstream(branch).is_some(),
        hash,
    ))
}

/// Have the site's branch follow what tonk 0.6 kept on the server, where it
/// migrated the branch there and this goes back to what was before
/// ([`before`]). Whether it does now and did not before.
async fn follows_kept(site: &TonkSite) -> bool {
    if !before::goes_back() {
        return false;
    }
    match site.branch().await {
        Ok(session) => tonk_account::peer::follow_kept(session.handle(), &site.operator).await,
        Err(_) => false,
    }
}

fn map_fetch_error(error: FetchError) -> SyncError {
    match error {
        FetchError::BranchHasNoUpstream { branch } => SyncError::UpstreamNotConfigured { branch },
        other => classify_failure(&other),
    }
}

async fn run_remote<T, E>(
    operation: &'static str,
    target: String,
    future: impl std::future::Future<Output = Result<T, E>>,
    map_operation: impl FnOnce(E) -> SyncError,
) -> Result<T, SyncError> {
    crate::remote_deadline::run(operation, target, future)
        .await
        .map_err(|error| map_run_error(error, map_operation))
}

fn map_run_error<E>(
    error: crate::remote_deadline::RunError<E>,
    map_operation: impl FnOnce(E) -> SyncError,
) -> SyncError {
    match error {
        crate::remote_deadline::RunError::Operation(error) => map_operation(error),
        crate::remote_deadline::RunError::Timeout(timeout) => SyncError::Timeout {
            operation: timeout.operation,
            target: timeout.target,
            seconds: timeout.seconds,
        },
        crate::remote_deadline::RunError::Configuration(error) => SyncError::Io(error.to_string()),
    }
}

fn upstream_target(branch: &Branch) -> String {
    match tonk_account::peer::upstream(branch) {
        Some(Upstream::Remote { remote, branch, .. }) => format!("{}/{branch}", remote.name()),
        Some(Upstream::Local { branch, .. }) => format!("local/{branch}"),
        Some(Upstream::Unreachable { target, .. }) => format!("unreachable upstream {target}"),
        None => format!("configured upstream for {}", branch.name()),
    }
}

fn map_push_error(error: PushError) -> SyncError {
    match error {
        PushError::BranchHasNoUpstream { branch } => SyncError::UpstreamNotConfigured { branch },
        // A push that loses the race for the upstream head after the
        // fast-forward check passed is refused by the conditional head
        // write instead. Either way the upstream moved: pull and retry.
        PushError::NonFastForward { .. }
        | PushError::Publish(dialog_repository::PublishError::VersionMismatch { .. }) => {
            SyncError::NonFastForward
        }
        PushError::WriterRacedItself { branch, .. } => SyncError::RivalWriter { branch },
        other => classify_failure(&other),
    }
}

fn map_pull_error(error: PullError) -> SyncError {
    match error {
        PullError::BranchHasNoUpstream { branch } => SyncError::UpstreamNotConfigured { branch },
        PullError::WriterRacedItself { branch, .. } => SyncError::RivalWriter { branch },
        other => classify_failure(&other),
    }
}

/// What a person reads when what is stored on this device was moved by a newer
/// version of tonk, so this one cannot open it.
pub const DEVICE_MOVED: &str = "what tonk keeps on this device was moved by a newer version of \
     tonk, so this version cannot open it; run `tonk update`. Nothing was lost";

/// What a person reads when a newer version of tonk moved their account, so
/// this one cannot sync it.
pub const ACCOUNT_MOVED: &str = "your account was moved by a newer version of tonk, so this \
     version can no longer sync it; run `tonk update`. What is here can still be read, and \
     changes made here are kept";

/// `text`, which says why the account did not sync, or [`ACCOUNT_MOVED`] in
/// its place where `text` holds dialog's refusal of a head in a newer format.
pub fn or_account_moved(text: impl std::fmt::Display) -> String {
    let text = text.to_string();
    if says_newer_format(&text) {
        ACCOUNT_MOVED.to_owned()
    } else {
        text
    }
}

/// `text`, or [`DEVICE_MOVED`] in its place where `text` holds dialog's
/// refusal of a head in a newer format.
pub fn or_device_moved(text: impl std::fmt::Display) -> String {
    let text = text.to_string();
    if says_newer_format(&text) && !text.starts_with(DEVICE_MOVED) {
        DEVICE_MOVED.to_owned()
    } else {
        text
    }
}

fn classify_failure(error: &(dyn std::error::Error + 'static)) -> SyncError {
    if is_newer_format(error) {
        return SyncError::NewerFormat;
    }
    match rejection(error) {
        Some((reason, permanent)) => SyncError::Rejected { reason, permanent },
        None => SyncError::Io(error.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dialog_repository::{PublishError, ResolveError};

    mod classifying_a_failure {
        use super::*;

        /// The decision is buried under two layers that render it
        /// transparently, which is where a source-walk alone loses it.
        #[dialog_common::test]
        fn only_expiry_and_standard_revocation_are_permanent_delivery_decisions() {
            let did: dialog_varsig::Did =
                "did:key:z6MkhFDyBYNT1Y1jNj8RJKVc7CWurCVPmrnGEGmbYxvwHJkX"
                    .parse()
                    .unwrap();
            for (reason, expected) in [
                (
                    AuthorizeError::Expired {
                        expiration: 10,
                        at: 11,
                    },
                    PermanentRejection::Expired,
                ),
                (
                    AuthorizeError::Revoked {
                        subject: did,
                        certificate: None,
                        revocation: None,
                    },
                    PermanentRejection::Revoked,
                ),
            ] {
                let error = PushError::Publish(PublishError::from(reason));
                assert!(
                    matches!(map_push_error(error), SyncError::Rejected { permanent: Some(actual), .. } if actual == expected)
                );
            }
        }

        #[dialog_common::test]
        fn it_reads_a_decision_out_of_the_wrappers_that_hide_it() {
            let denial = AuthorizeError::PolicyViolation {
                predicate: "subject is provisioned".to_owned(),
            };
            let error = PushError::FetchRemoteBranch(ResolveError::from(denial).into());

            let SyncError::Rejected { reason, permanent } = map_push_error(error) else {
                panic!("an access decision must not read as transport failure");
            };
            assert!(reason.contains("subject is provisioned"), "{reason}");
            assert!(permanent.is_none());
        }

        /// "We could not answer" is not "no". Reporting it as a denial would
        /// stop someone whose next move is simply to try again.
        #[dialog_common::test]
        fn it_leaves_a_service_that_could_not_answer_as_a_plain_failure() {
            for undecided in [
                AuthorizeError::Unavailable {
                    detail: "key store unreachable".to_owned(),
                },
                AuthorizeError::UnavailableProof {
                    link: "bafy".to_owned(),
                },
                AuthorizeError::Malformed {
                    detail: "not cbor".to_owned(),
                },
            ] {
                let error = PushError::Publish(PublishError::from(undecided));

                assert!(
                    matches!(map_push_error(error), SyncError::Io(_)),
                    "an unanswered request must not read as a denial"
                );
            }
        }
    }

    mod classifying_a_newer_format {
        use super::*;

        #[dialog_common::test]
        fn it_puts_an_update_in_place_of_dialogs_words_only() {
            let refusal = PullError::from(newer());
            assert_eq!(
                or_device_moved(format!("failed to open profile: {refusal}")),
                DEVICE_MOVED
            );
            assert_eq!(
                or_device_moved("failed to open profile: permission denied"),
                "failed to open profile: permission denied"
            );
            assert_eq!(
                or_account_moved(format!("account pull failed: {refusal}")),
                ACCOUNT_MOVED
            );
            assert_eq!(
                or_account_moved("account pull failed: connection refused"),
                "account pull failed: connection refused"
            );
        }

        use dialog_corpus::DialogCorpusError;
        use dialog_repository::FetchRemoteBranchError;

        fn newer() -> DialogCorpusError {
            DialogCorpusError::NewerFormat {
                level: 1,
                reads_up_to: 0,
            }
        }

        #[dialog_common::test]
        fn it_asks_for_an_update_on_a_pull_and_a_push() {
            for error in [
                map_pull_error(PullError::from(newer())),
                map_push_error(PushError::from(newer())),
            ] {
                assert!(matches!(error, SyncError::NewerFormat), "{error}");
                let said = error.to_string();
                assert!(said.contains("moved by a newer version of tonk"), "{said}");
                assert!(said.contains("`tonk update`"), "{said}");
                assert!(said.contains("can still be read"), "{said}");
                assert!(said.contains("then `tonk push`"), "{said}");
            }
        }

        #[dialog_common::test]
        fn it_does_not_ask_for_an_update_when_the_network_failed() {
            let unreachable = || ResolveError::Io(std::io::Error::other("connection refused"));
            for error in [
                map_pull_error(FetchRemoteBranchError::from(unreachable()).into()),
                map_push_error(FetchRemoteBranchError::from(unreachable()).into()),
                map_fetch_error(FetchRemoteBranchError::from(unreachable()).into()),
            ] {
                assert!(matches!(error, SyncError::Io(_)), "{error}");
                assert!(!error.to_string().contains("tonk update"), "{error}");
            }
        }
    }

    mod classifying_a_deadline {
        use super::*;

        #[dialog_common::test]
        fn every_sync_phase_retains_its_exact_name_and_remote_uncertainty() {
            for operation in [
                "push active branch",
                "push metadata",
                "pull active branch",
                "pull metadata",
                "fetch status",
            ] {
                let error = map_run_error(
                    crate::remote_deadline::RunError::<()>::Timeout(
                        crate::remote_deadline::Timeout {
                            operation: operation.to_owned(),
                            target: "origin/main".to_owned(),
                            seconds: 17,
                        },
                    ),
                    |()| unreachable!("a timeout has no operation error"),
                );
                let SyncError::Timeout {
                    operation: actual,
                    target,
                    seconds,
                } = &error
                else {
                    panic!("deadline must remain typed: {error}");
                };
                assert_eq!(actual, operation);
                assert_eq!(target, "origin/main");
                assert_eq!(*seconds, 17);
                assert!(error.to_string().contains("remote outcome may be unknown"));
            }
        }
    }
}
