//! Until the trial of dialog 0.6 is over, a build leaves what an earlier
//! release wrote as it is, unless its person asks for the move.
//!
//! Moving a space is for good and reaches everyone it is shared with, so
//! nobody may do it by opening one with a build they try. Every move passes
//! [`admitted`], whichever program makes it, and it is no by default.

use std::ffi::OsStr;

use async_trait::async_trait;
use dialog_capability::Did;

use crate::{Libraries, ReactorError};

/// The variable that asks for it, natively.
pub const CONVERT: &str = "TONK_CONVERT_SPACES";

/// Whether `value`, that of [`CONVERT`], asks for it.
pub fn asked(value: Option<&OsStr>) -> bool {
    value.is_some_and(|value| value == "1")
}

/// Why nothing an earlier release wrote is moved, and how to ask for it.
pub fn refusal() -> String {
    let how = if cfg!(target_arch = "wasm32") {
        "Ask for it on its page".to_owned()
    } else {
        format!("Set {CONVERT}=1")
    };
    format!(
        "an earlier tonk wrote this, and this build is a trial that would convert it for good, \
         and for everyone it is shared with once it is pushed. Nothing was changed. {how} to convert it, on a copy first"
    )
}

/// Refuse to move the space `subject` where its person has not asked for it.
/// It is asked before a pull and before anything is written.
pub(crate) fn admitted(libraries: &dyn Libraries, subject: &Did) -> Result<(), ReactorError> {
    if libraries.converts(subject) {
        return Ok(());
    }
    Err(ReactorError::Held { reason: refusal() })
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
}
