//! What a person is told of a space that has to be moved to this release and
//! waits for something first, and what they can do about it.
//!
//! `<tonk-display>` says it in its own place. `<tonk-site>` says it in the
//! place of its guest: what a space's page holds may be anybody's, so a guest
//! may not choose a move, and the buttons have to stand outside of it.

use crate::Move;

/// What is said of a space that waits, and what is offered.
pub struct Waits {
    /// The name of its icon.
    pub icon: &'static str,
    /// Its heading.
    pub title: &'static str,
    /// Its explanation.
    pub message: &'static str,
    /// Its buttons, each with the move it chooses, or with none for asking
    /// the worker again.
    pub choices: &'static [(&'static str, Option<Move>)],
}

/// What the button says that goes on without the server.
pub const ALONE: &str = "Update without the server";

/// The space has to be pulled before it is moved, and its server can't be
/// reached. What is said of the data holds: the worker writes nothing before.
pub const NO_SERVER: Waits = Waits {
    icon: "plug",
    title: "This space has to connect once to finish an update",
    message: "Nothing is lost: everything in it is on this device, with the changes you have \
              not sent yet. It goes on by itself once you are connected.",
    choices: &[("Try again", None)],
};

/// The same where this device has no proof yet that it may read the space.
pub const NO_ACCESS: Waits = Waits {
    icon: "lock",
    title: "This space has to connect once to finish an update",
    message: "Nothing is lost: everything in it is on this device, with the changes you have \
              not sent yet. This device has no access to the space's server yet. Signing in may \
              be needed. You can also update without the server: what others changed meanwhile is \
              added once there is access.",
    choices: &[("Try again", None), (ALONE, Some(Move::Alone))],
};

/// This build is a trial, which moves only what a person asks it to.
pub const EARLIER_RELEASE: Waits = Waits {
    icon: "box-archive",
    title: "Written by an earlier version of Tonk",
    message: "This is a trial of the next version. It has changed nothing here, and shows \
              nothing until the space is converted. That is for good, and once it is sent, for \
              everyone it is shared with. Try it on a copy first.",
    choices: &[("Convert this space", Some(Move::Convert))],
};

/// A later version of tonk moved what the space's server holds, so it can be
/// neither caught up with nor moved here. The page asks for the update in a
/// strip of its own.
pub const OUTDATED: Waits = Waits {
    icon: "arrows-rotate",
    title: "This app needs an update",
    message: "A newer version of tonk moved this space. Nothing is lost: everything in it is on \
              this device, with the changes you have not sent yet. Update the app to open it.",
    choices: &[],
};

/// Whether this page may choose a move: tonk's own, or the profile's in its
/// frame. The portal refuses it to every other, whose views may be anybody's,
/// so a button for it there could do nothing.
#[cfg(target_arch = "wasm32")]
pub fn may_move() -> bool {
    use crate::{bridge, location::Location};
    if bridge::context_field("origin").is_none() {
        return true;
    }
    let with = bridge::context_field("with").and_then(|with| with.parse::<Location>().ok());
    with.is_some_and(|with| with.profile())
}

/// What `control`, the name of a stream's control frame, says a space waits
/// for, if it says that.
pub fn of(control: &str) -> Option<&'static Waits> {
    match control {
        "waits-for-connection" => Some(&NO_SERVER),
        "waits-for-access" => Some(&NO_ACCESS),
        "earlier-release" => Some(&EARLIER_RELEASE),
        "update-needed" => Some(&OUTDATED),
        _ => None,
    }
}
