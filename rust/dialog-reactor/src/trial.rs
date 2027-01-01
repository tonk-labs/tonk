//! Whether this build is being tried or released, and what that means for
//! what an earlier release wrote.
//!
//! Moving a space is for good and reaches everyone it is shared with, so
//! nobody may do it by opening one with a build they try: a trial leaves it
//! as it is, unless its person asks for the move. A release moves it when it
//! is opened, for the people who used the earlier one have nothing else to
//! open it with.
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
    /// To replace the earlier release: it moves what that one wrote.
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

/// The variable that asks a trial for the move, natively.
pub const CONVERT: &str = "TONK_CONVERT_SPACES";

/// Whether whatever is opened is moved: a release does so, and a trial where
/// `value`, that of [`CONVERT`], asks for it.
pub fn converts(value: Option<&OsStr>) -> bool {
    build() == Build::Release || value.is_some_and(|value| value == "1")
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
    "Ask for it on its page to convert it, on a copy first"
} else {
    "Whether to convert it is for its person to decide"
};

/// Why nothing an earlier release wrote is moved, ending in `asking`: how the
/// one who reads it goes on.
pub fn refusal(asking: &str) -> String {
    format!(
        "an earlier tonk wrote this, and this build is a trial that would convert it for good, \
         for everyone it is shared with. Nothing was changed. {asking}"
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
    fn it_converts_in_a_release_and_in_a_trial_that_was_asked() {
        let asked = Some(OsStr::new("1"));
        for value in [None, Some(OsStr::new("")), Some(OsStr::new("0"))] {
            let trial = helpers::as_of(Build::Trial);
            assert!(!converts(value));
            drop(trial);
            let _release = helpers::as_of(Build::Release);
            assert!(converts(value));
        }
        let _trial = helpers::as_of(Build::Trial);
        assert!(converts(asked));
    }
}
