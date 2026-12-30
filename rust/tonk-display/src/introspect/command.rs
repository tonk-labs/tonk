//! A command that a handler of a view sends, described without the DOM.

use serde::{Deserialize, Serialize};

/// One interaction a rendered element binds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Command {
    /// A stable-per-snapshot identifier.
    pub id: u32,
    /// The command it sends, `space/create`.
    pub command: String,
    /// The event it answers, or `None` when nothing listens.
    pub event_type: Option<String>,
    /// The attribute the handler is written in, `onclick`.
    pub attribute: String,
}

impl Command {
    /// The short label for the indicator badge: `click → space/create`,
    /// or `?? → space/create` when nothing is listening.
    pub fn label(&self) -> String {
        let trigger = self.event_type.as_deref().unwrap_or("??");
        format!("{trigger} \u{2192} {}", self.command)
    }

    /// Whether anything listens for its event.
    pub fn is_live(&self) -> bool {
        self.event_type.is_some()
    }
}
