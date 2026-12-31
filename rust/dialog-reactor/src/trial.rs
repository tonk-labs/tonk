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
//! Every move passes [`admitted`], whichever of them makes it.

use std::ffi::OsStr;

use async_trait::async_trait;
use dialog_capability::Did;
use dialog_repository::Revision;

use crate::{Libraries, ReactorError};

/// Which build this is. Releasing 0.6 is changing this to
/// [`Build::Release`], and nothing else.
pub const BUILD: Build = Build::Trial;

/// What a build is made for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Build {
    /// To be tried: it moves nothing its person did not ask for.
    Trial,
    /// To replace the earlier release: it moves what that one wrote.
    Release,
}

/// The variable that asks a trial for the move, natively.
pub const CONVERT: &str = "TONK_CONVERT_SPACES";

/// Whether whatever is opened is moved: a release does so, and a trial where
/// `value`, that of [`CONVERT`], asks for it.
pub fn converts(value: Option<&OsStr>) -> bool {
    build() == Build::Release || value.is_some_and(|value| value == "1")
}

fn build() -> Build {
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
/// wrote it and `subject`, the branch it would come into, may not be moved.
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
    subject: &Did,
    head: &Revision,
) -> Result<(), ReactorError> {
    match head.format.await_migration() {
        true => admitted(libraries, subject),
        false => Ok(()),
    }
}

/// Refuse to move the space `subject` where its person has not asked for it.
/// It is asked before a pull and before anything is written.
pub(crate) fn admitted(libraries: &dyn Libraries, subject: &Did) -> Result<(), ReactorError> {
    if libraries.converts(subject) {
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

    fn converts(&self, _: &Did) -> bool {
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
