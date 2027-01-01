//! Who decides that what an earlier release wrote is moved to this one.
//!
//! Moving a space is for good and reaches everyone it is shared with, so
//! opening one doesn't move it: its person is asked, and can go on reading it
//! as it is. So is an account, which is on the person's other devices too.
//! What a profile holds on one device alone a release moves when it starts,
//! for without it there is nobody to ask. A trial leaves that as well, so that
//! a build somebody tries changes nothing of theirs.
//!
//! [`BUILD`] is the one place that says which this is, for the browser's
//! worker, the command line, the agent peer and the hosted server alike.
//! Every move passes [`admitted`], whichever of them makes it, and what a
//! browser's worker may reach goes by it as well.

use std::ffi::OsStr;

use async_trait::async_trait;
use dialog_capability::Did;
use dialog_repository::{Branch, Revision};

use crate::{Libraries, ReactorError};

pub use tonk_migration::is_unconverted;

/// The branches beside `main` that a profile keeps what is its own in: its
/// records, and the profiles that this device knows. They follow nothing,
/// whichever account the profile is signed in to.
const OWN: [&str; 2] = ["meta", "roster"];

/// What a person is asked about, and asks for: the space of a branch. A
/// profile holds a branch for each account that was signed in to with it, and
/// each of those is a space of its own, moved for everyone who has it.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Asked {
    of: Did,
    /// The other space that the branch is synced with.
    account: Option<String>,
    /// Whether it is what a profile keeps for itself.
    own: bool,
}

impl Asked {
    /// About `branch`.
    pub fn of(branch: &Branch) -> Self {
        let itself = branch.of().to_string();
        let account = tonk_migration::follows(branch).filter(|space| *space != itself);
        Self {
            of: branch.of().clone(),
            own: account.is_none() && OWN.contains(&branch.name()),
            account,
        }
    }

    /// About `space` itself, and no account that a branch of it follows.
    pub fn space(space: &Did) -> Self {
        Self {
            of: space.clone(),
            account: None,
            own: false,
        }
    }

    /// Whether who asked for this asked for `other` as well: it is of the same
    /// space, and follows the same one. What a profile keeps for itself goes
    /// with any account of it.
    pub fn covers(&self, other: &Self) -> bool {
        self.of == other.of && (self.account == other.account || other.own)
    }

    /// Whether a release moves this unasked: what a profile keeps for itself,
    /// which is on this device alone. An account is on the person's other
    /// devices too, and those of the earlier release are shut out of it.
    pub fn is_of_this_device(&self) -> bool {
        self.own
    }
}

/// Which build this is: what `TONK_BUILD` said where it was compiled, `trial`
/// or `release`. One that says nothing is a trial. The workflows that publish
/// a release say so, and no line here is changed for it.
pub const BUILD: Build = Build::said(option_env!("TONK_BUILD"));

/// What a build is made for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Build {
    /// To be tried: it moves nothing its person did not ask for.
    Trial,
    /// To replace the earlier release: it moves what is on one device alone,
    /// and a space or an account once its person asks for it.
    Release,
}

impl Build {
    /// The build `value` names. Any other word stops the build, so that a
    /// release misspelt is not published as a trial.
    const fn said(value: Option<&str>) -> Self {
        let Some(value) = value else {
            return Self::Trial;
        };
        match value.as_bytes() {
            b"release" => Self::Release,
            b"trial" | b"" => Self::Trial,
            _ => panic!("TONK_BUILD is neither `trial` nor `release`"),
        }
    }
}

/// The variable that asks for the move, natively.
pub const CONVERT: &str = "TONK_CONVERT_SPACES";

/// Whether `value`, that of [`CONVERT`], asks for the move of whatever is
/// opened.
pub fn converts(value: Option<&OsStr>) -> bool {
    value.is_some_and(|value| value == "1")
}

/// Whether this build moves `asked` with nobody asking for it.
pub fn moves_unasked(asked: &Asked) -> bool {
    build() == Build::Release && asked.is_of_this_device()
}

/// What this code goes by: [`BUILD`], or what a test put in its place.
pub fn build() -> Build {
    #[cfg(any(test, feature = "helpers"))]
    if let Some(build) = helpers::stand_in() {
        return build;
    }
    BUILD
}

/// Tests of what one build does, whichever [`BUILD`] is.
#[cfg(any(test, feature = "helpers"))]
pub mod helpers {
    use std::cell::Cell;

    use super::Build;

    thread_local! {
        static STAND_IN: Cell<Option<Build>> = const { Cell::new(None) };
    }

    pub(super) fn stand_in() -> Option<Build> {
        STAND_IN.get()
    }

    /// Puts back what was, when dropped.
    #[must_use = "it holds until it is dropped"]
    #[derive(Debug)]
    pub struct StandIn(Option<Build>);

    impl Drop for StandIn {
        fn drop(&mut self) {
            STAND_IN.set(self.0);
        }
    }

    /// Have this thread's code be of `build`.
    pub fn as_of(build: Build) -> StandIn {
        StandIn(STAND_IN.replace(Some(build)))
    }
}

/// How whoever is refused goes on, where [`Libraries::asking`] says nothing
/// else. An agent reads it too, and is told that the move is not its own to
/// make.
pub const ASKING: &str = if cfg!(target_arch = "wasm32") {
    "Open the space in Tonk to migrate it"
} else {
    "Whether to migrate it is for its person to decide, who can do it where they open the space \
     in Tonk"
};

/// Why nothing an earlier release wrote is moved, ending in `asking`: how the
/// one who reads it goes on.
pub fn refusal(asking: &str) -> String {
    let trial = match build() {
        // The browser's page for this goes by these words.
        Build::Trial => ", and this build is a trial",
        Build::Release => "",
    };
    format!(
        "an earlier tonk wrote this{trial}. It has to be migrated before it can be changed, for \
         good and for everyone it is shared with. Nothing was changed. {asking}"
    )
}

/// Refuse to take in `head`, which a server holds, where an earlier release
/// wrote it and `asked`, the branch it would come into, may not be moved.
///
/// Asked before a branch of this release first follows what a server holds, as
/// that of a profile does when it signs in to an account. Taken in, the branch
/// is one of the earlier release, and nothing opens it any more.
///
/// # Errors
///
/// [`ReactorError::Held`], with how to ask for the move.
pub fn takes(
    libraries: &dyn Libraries,
    asked: &Asked,
    head: &Revision,
) -> Result<(), ReactorError> {
    match head.format.await_migration() {
        true => admitted(libraries, asked),
        false => Ok(()),
    }
}

/// Refuse to move the space of `asked` where its person has not asked for it.
/// It is asked before a pull and before anything is written.
pub(crate) fn admitted(libraries: &dyn Libraries, asked: &Asked) -> Result<(), ReactorError> {
    if libraries.converts(asked) {
        return Ok(());
    }
    let reason = refusal(libraries.asking());
    Err(ReactorError::Held { reason })
}

/// The libraries `0`, for one who asked for the move of whatever is opened.
#[derive(Clone, Copy, Debug)]
pub struct Converting<L>(pub L);

#[cfg_attr(not(target_arch = "wasm32"), async_trait)]
#[cfg_attr(target_arch = "wasm32", async_trait(?Send))]
impl<L: Libraries> Libraries for Converting<L> {
    async fn text(&self, source: &str) -> Result<String, String> {
        self.0.text(source).await
    }

    fn converts(&self, _: &Asked) -> bool {
        true
    }

    fn asks_before_sending(&self) -> bool {
        self.0.asks_before_sending()
    }

    fn asking(&self) -> &str {
        self.0.asking()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[dialog_common::test]
    fn it_is_a_trial_unless_the_build_says_release() {
        assert_eq!(Build::said(None), Build::Trial);
        assert_eq!(Build::said(Some("")), Build::Trial);
        assert_eq!(Build::said(Some("trial")), Build::Trial);
        assert_eq!(Build::said(Some("release")), Build::Release);
    }

    #[dialog_common::test]
    fn it_moves_a_space_only_where_somebody_asked() {
        for value in [None, Some(OsStr::new("")), Some(OsStr::new("0"))] {
            assert!(!converts(value));
        }
        assert!(converts(Some(OsStr::new("1"))));
        let space = Asked::space(&"did:key:zSpace".parse().unwrap());
        let account = Asked {
            account: Some("did:key:zAccount".to_owned()),
            ..space.clone()
        };
        let own = Asked {
            own: true,
            ..space.clone()
        };
        for build in [Build::Trial, Build::Release] {
            let _build = helpers::as_of(build);
            assert!(!moves_unasked(&space));
            assert!(!moves_unasked(&account));
            assert_eq!(moves_unasked(&own), build == Build::Release);
        }
    }
}
