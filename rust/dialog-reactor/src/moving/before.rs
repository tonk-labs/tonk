//! What a branch was before it was moved, as a branch of its own.

use dialog_effects::authority::Identify;
use dialog_repository::{
    Branch, ConnectedBranch, ConnectedReplica, FetchError, PublishError, PullError, PushError,
    REGISTRY, RepositoryMemoryExt as _, Revision, Upstream, registry,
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
    let named = match name.rsplit_once('-') {
        Some((named, head))
            if head.len() == 16 && head.bytes().all(|byte| byte.is_ascii_hexdigit()) =>
        {
            named
        }
        // The one on the server, where a person opened it here.
        _ => name,
    };
    named
        .strip_suffix(BEFORE)
        .is_some_and(|branch| branch.len() > 1 && branch.ends_with('-'))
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
/// kept there too, and the branch here follows that one: what this device
/// doesn't hold is fetched by it ([`keep_there`]).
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
    if branch.name() == REGISTRY {
        return keep_list(branch, env).await;
    }
    if is_aside(branch.name()) || !is_earlier(branch, env).await? {
        return Ok(());
    }
    let there = keep_there(branch, sent, env).await?;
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
    keep_list(&registry, env).await?;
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
    keep_list(&registry, env).await
}

/// Keep the list of a space's branches as the earlier release reads it, which
/// opens no branch of the space without it. What Dialog writes there stays
/// readable to it, such as the branch just kept and what that one follows.
/// What tonk writes there later does not.
async fn keep_list<Env: MoveProvider>(registry: &Branch, env: &Env) -> Result<(), ReactorError> {
    let Some(head) = registry.revision() else {
        return Ok(());
    };
    if !matches!(head.format.level(), Ok(0)) {
        return Ok(());
    }
    let name = name(REGISTRY, &head);
    let kept = registry.subject().branch(name.as_str()).open();
    let kept = kept.perform(env).await.map_err(failed)?;
    if kept.revision().as_ref() != Some(&head) {
        kept.reset(head).perform(env).await.map_err(failed)?;
    }
    Ok(())
}

/// How often the server's head is offered again where another device was first.
const ATTEMPTS: usize = 4;

/// Keep the head of the server that `branch` follows, there, and give the
/// branch that holds it. It held that head already, so only the name is sent.
/// `None` where the server holds none.
///
/// It is one branch for all devices, `main-before-0.6`, so that each of them
/// finds it and they still have each other's edits if they go back. With `sent`
/// false nothing is sent: where another device moved the branch, it kept that
/// one before, and it is looked up.
async fn keep_there<Env: MoveProvider>(
    branch: &Branch,
    sent: bool,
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
    let earlier = matches!(head.format.level(), Ok(0));
    if earlier && !sent {
        // Whoever moves it keeps it, this device maybe.
        return Ok(None);
    }
    let kept = remote.branch(format!("{followed}-{BEFORE}")).open();
    let kept = kept.perform(env).await.map_err(failed)?;
    if !earlier {
        let held = kept.fetch().perform(env).await;
        let held =
            held.map_err(|error| waits(branch, PullError::from(FetchError::from(error)).into()))?;
        return Ok(held.is_some().then_some(kept));
    }
    for attempt in 1.. {
        let held = kept.revision();
        // No head takes the place of another that is in no branch then: a
        // device that went back can have written to this one, and one of the
        // earlier release can have sent more since it was kept.
        let (aside, next) = match held {
            Some(held) if held == head => break,
            Some(held) if held.edition >= head.edition => (Some(head.clone()), None),
            held => (held, Some(head.clone())),
        };
        if let Some(aside) = aside {
            let name = name(&followed, &aside);
            let other = remote.branch(name.as_str()).open().perform(env).await;
            let other = other.map_err(failed)?;
            // Its name says which head it holds, so one that is there is it.
            if other.revision().is_none() {
                match publish(&other, aside, &remote, env).await {
                    Ok(()) | Err(PublishError::VersionMismatch { .. }) => {}
                    Err(error) => return Err(waits(branch, PushError::from(error).into())),
                }
            }
        }
        let Some(next) = next else { break };
        match publish(&kept, next, &remote, env).await {
            Ok(()) => break,
            // Another device kept it, or this one did and never heard of it.
            Err(PublishError::VersionMismatch { .. }) if attempt < ATTEMPTS => {
                let held = kept.fetch().perform(env).await;
                held.map_err(|error| {
                    waits(branch, PullError::from(FetchError::from(error)).into())
                })?;
            }
            Err(error) => return Err(waits(branch, PushError::from(error).into())),
        }
    }
    Ok(Some(kept))
}

/// Publish `head` in `kept`, a branch on the server. Dialog sends no head of an
/// earlier release itself, lest a branch it moved is taken back. This one is
/// new, and nothing moves it.
async fn publish<Env: MoveProvider>(
    kept: &ConnectedBranch,
    head: Revision,
    remote: &ConnectedReplica,
    env: &Env,
) -> Result<(), PublishError> {
    let publish = kept.upstream().publish(head);
    publish.perform(&remote.connection(env)).await
}
