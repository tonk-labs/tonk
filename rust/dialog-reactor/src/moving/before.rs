//! What a branch was before it was moved, as a branch of its own.

use dialog_effects::authority::Identify;
use dialog_repository::{
    Branch, ConnectedBranch, PublishError, REGISTRY, RepositoryMemoryExt as _, Revision, Upstream,
    registry,
};

use super::{Libraries, MoveProvider, failed, is_aside, is_earlier, is_shut, relocate, waits};
use crate::error::ReactorError;
use crate::trial::Converting;

/// What stands between the name of a branch and its head in the name of what
/// it was before the move.
const BEFORE: &str = "before-0.6";

/// The branch that holds `branch` as the earlier release left it at `head`.
/// Each head has one of its own, so a move that begins again over a later head
/// writes over none, and two devices that keep the same one name it alike.
pub(crate) fn name(branch: &str, head: &Revision) -> String {
    let head = blake3::hash(format!("{head:?}").as_bytes()).to_hex();
    format!("{branch}-{BEFORE}-{}", &head[..16])
}

/// Whether the branch `name` is one that [`keep`] made. It stays as it is: no
/// move takes it along, and nothing is written to it.
pub fn is_kept(name: &str) -> bool {
    let Some((named, head)) = name.rsplit_once('-') else {
        return false;
    };
    named
        .strip_suffix(BEFORE)
        .is_some_and(|branch| branch.len() > 1 && branch.ends_with('-'))
        && head.len() == 16
        && head.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// Refuse to move the branch `name` where it is such a one.
///
/// # Errors
///
/// [`ReactorError::Kept`].
pub(crate) fn may_leave(name: &str) -> Result<(), ReactorError> {
    match is_kept(name) {
        true => Err(ReactorError::Kept {
            branch: name.to_owned(),
        }),
        false => Ok(()),
    }
}

/// Keep what an earlier release wrote in `branch`, before it is moved, as a
/// branch of its own that is never moved: the way back. Nothing where it has
/// been converted already, or where it is only there to be read.
///
/// Called before the pull too, `sent` false: where another device moved the
/// branch first, what this one had not sent is in no other head of its own.
///
/// It points at the head as it is, so no data is written a second time, and
/// that release reads it. Where the move is to be sent, the server's head is
/// kept there too, under the same kind of name, and the branch here follows
/// that one: what this device doesn't hold is fetched by it.
///
/// # Errors
///
/// Why it could not be made. The branch is not to be moved then.
pub(crate) async fn keep<Env: MoveProvider>(
    branch: &Branch,
    sent: bool,
    libraries: &dyn Libraries,
    env: &Env,
) -> Result<(), ReactorError> {
    let Some(head) = branch.revision() else {
        return Ok(());
    };
    if branch.name() == REGISTRY || is_aside(branch.name()) || !is_earlier(branch, env).await? {
        return Ok(());
    }
    let there = if sent {
        keep_there(branch, env).await?
    } else {
        None
    };
    let subject = branch.subject();
    let name = name(branch.name(), &head);
    let kept = subject.branch(name.as_str()).open().perform(env).await;
    let kept = kept.map_err(failed)?;
    if kept.revision().as_ref() != Some(&head) {
        kept.reset(head).perform(env).await.map_err(failed)?;
    }
    // So that it is listed beside the others. What an earlier release wrote in
    // the registry is converted first, as for any write to it: after one, it
    // is not found to wait for that any more.
    let registry = subject.registry().open().perform(env).await;
    let registry = registry.map_err(failed)?;
    if is_shut(&registry, env).await? {
        relocate(&registry, &Converting(libraries), env).await?;
    }
    if let Some(there) = &there {
        kept.set_upstream(there)
            .perform(env)
            .await
            .map_err(failed)?;
    }
    let operator = Identify.perform(env).await.map_err(failed)?;
    registry::record(&registry, &operator, &name, env).await?;
    Ok(())
}

/// Keep the head of the server that `branch` follows, there. It held that one
/// already, so only the name is sent. `None` where the server holds none.
async fn keep_there<Env: MoveProvider>(
    branch: &Branch,
    env: &Env,
) -> Result<Option<ConnectedBranch>, ReactorError> {
    let Some(Upstream::Remote {
        remote,
        branch: followed,
        ..
    }) = tonk_account::peer::upstream(branch)
    else {
        return Ok(None);
    };
    let there = remote.branch(followed.as_str()).open().perform(env).await;
    let Some(head) = there.map_err(failed)?.revision() else {
        return Ok(None);
    };
    let name = name(&followed, &head);
    let kept = remote.branch(name.as_str()).open().perform(env).await;
    let kept = kept.map_err(failed)?;
    if kept.revision().is_some() {
        return Ok(Some(kept));
    }
    // Dialog sends no head of an earlier release itself, lest a branch it
    // moved is taken back. This one is new, and nothing moves it.
    let publish = kept.upstream().publish(head);
    match publish.perform(&remote.connection(env)).await {
        // Another device kept it, or this one did and never heard of it.
        Ok(()) | Err(PublishError::VersionMismatch { .. }) => Ok(Some(kept)),
        Err(error) => Err(waits(
            branch,
            dialog_repository::PushError::from(error).into(),
        )),
    }
}
