//! What a page's `window.tonk.invoke` asks the worker to send.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// A command and its record, as a script has them. The worker reads what each
/// member is from the command's declaration on the branch, and refuses one
/// that doesn't fit.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Invocation {
    /// The command as the library declares it: `:space/create`.
    pub command: String,
    /// Its members by name. One that is `null` is left out.
    #[serde(default)]
    pub record: Map<String, Value>,
    /// The command's own entity, which its status is written of.
    pub this: String,
    /// When the page sent it, in milliseconds since the epoch, where the
    /// command is to be followed: its state is then kept for the session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub followed_at: Option<f64>,
}

/// The body of `/transact` that sends one.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InvokeRequest {
    /// The command to send.
    pub invoke: Invocation,
}
