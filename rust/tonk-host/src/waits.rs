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
    /// Its explanation where what is here is shown beside it, to be read.
    pub reading: &'static str,
    /// Its buttons, each with the move it chooses, or with none for asking
    /// the worker again.
    pub choices: &'static [(&'static str, Option<Move>)],
    /// Whether the person can sign out where it is said. An account that
    /// waits keeps its settings shut, and with them the way out there.
    pub signs_out: bool,
}

/// What the button says that sends the move of a paused space.
pub const SEND: &str = "Update and send once";

/// What the button says that leaves an account that waits.
pub const SIGN_OUT: &str = "Sign out";

/// The space has to be pulled before it is moved, and its server can't be
/// reached. What is said of the data holds: the worker writes nothing before.
pub const NO_SERVER: Waits = Waits {
    icon: "plug",
    title: "This space has to connect once to finish an update",
    message: "Connect once and it goes on by itself. Everything you wrote is still on this \
              device and will be sent. The space can't be shown before that, as not all of it \
              is on this device.",
    reading: "You can read it now. A change can't be saved until it has connected once, as an \
              update has to be finished first. It goes on by itself once you are connected, and \
              nothing you have not sent is lost.",
    choices: &[("Try again", None)],
    signs_out: false,
};

/// The update is being sent, which takes long on a slow connection.
pub const SENDING: Waits = Waits {
    icon: "arrows-rotate",
    title: "This space is finishing an update",
    message: "The update is being sent, which takes a while on a slow connection. The space is \
              shown as soon as that is done. Nothing is lost if you close Tonk: it goes on the \
              next time.",
    reading: "You can read it now. It can be changed as soon as the update is sent, which takes \
              a while on a slow connection. It goes on by itself, and nothing is lost if you \
              close Tonk.",
    choices: &[],
    signs_out: false,
};

/// The server doesn't let this device send the update: its access ended, or it
/// may only read, or it isn't signed in.
pub const NO_ACCESS: Waits = Waits {
    icon: "lock",
    title: "You have no access to change this space",
    message: "The space needs an update, and this device can't make it: your access has ended, \
              or lets you only read, or you are not signed in. Sign in, or ask the space's \
              owner for access. What you wrote and had not sent is kept on this device, and is \
              sent once you have access again. The space can't be shown before that, as not all \
              of it is on this device.",
    reading: "You can read it now, as it was when this device last connected. Your access has \
              ended, or lets you only read, or you are not signed in. To change it, sign in, or \
              ask the space's owner for access. What you wrote and had not sent is kept on this \
              device, and is sent once you have access again.",
    choices: &[("Try again", None)],
    signs_out: false,
};

/// The space can be read here while it waits, once all of it is on this device.
pub const FETCHING: Waits = Waits {
    icon: "download",
    title: "This space is being fetched",
    message: "All of it has to be on this device once before it can be shown. With a large space \
              that takes a while.",
    reading: "",
    choices: &[],
    signs_out: false,
};

/// The person paused the space, and its update has to be sent.
pub const PAUSED: Waits = Waits {
    icon: "pause",
    title: "This space is paused, and has an update to finish",
    message: "To finish it the space has to send once, with everything you changed and have not \
              sent yet. It stays paused after that.",
    reading: "You can read it now. To change it, its update has to be finished, and for that the \
              space has to send once, with everything you changed and have not sent yet. It \
              stays paused after that.",
    choices: &[(SEND, Some(Move::Send))],
    signs_out: false,
};

/// [`NO_SERVER`] of an account, which holds the person's spaces and settings:
/// the hub and the settings wait for it.
pub const ACCOUNT_NO_SERVER: Waits = Waits {
    icon: "plug",
    title: "Tonk has to connect once to finish an update",
    message: "Nothing is lost: your account and your spaces are on this device, with the changes \
              you have not sent yet. It goes on by itself once you are connected. You can also \
              sign out and use Tonk without this account: what is here stays on this device, and \
              is back when you sign in again.",
    reading: "You can open your spaces and read them now. Making, joining, renaming or removing one \
              has to wait until Tonk has connected once, as an update has to be finished first. \
              It goes on by itself once you are connected, and nothing you have not sent is lost.",
    choices: NO_SERVER.choices,
    signs_out: true,
};

/// [`NO_ACCESS`] of an account.
pub const ACCOUNT_NO_ACCESS: Waits = Waits {
    icon: "lock",
    title: "Tonk has to connect once to finish an update",
    message: "Nothing is lost: your account and your spaces are on this device, with the changes \
              you have not sent yet. The server does not let this device read your account now. \
              It goes on by itself once there is access. Sign out and in again to ask for access: \
              what is here stays on this device, and is back then.",
    reading: "You can open your spaces and read them now, as they were when this device last \
              connected. The server does not let this device read your account now. Sign out and in \
              again to ask for access: what is here stays on this device, and is back then.",
    choices: NO_ACCESS.choices,
    signs_out: true,
};

/// This build is a trial, which moves only what a person asks it to.
pub const EARLIER_RELEASE: Waits = Waits {
    icon: "box-archive",
    title: "Written by an earlier version of Tonk",
    message: "This is a trial of the next version. It has changed nothing here, and shows \
              nothing until the space is converted. That is for good, and once it is sent, for \
              everyone it is shared with. Try it on a copy first.",
    reading: "",
    choices: &[("Convert this space", Some(Move::Convert))],
    signs_out: false,
};

/// A later version of tonk moved what the space's server holds, so it can be
/// neither caught up with nor moved here. The page asks for the update in a
/// strip of its own.
pub const OUTDATED: Waits = Waits {
    icon: "arrows-rotate",
    title: "This app needs an update",
    message: "A newer version of tonk moved this space. Nothing is lost: everything in it is on \
              this device, with the changes you have not sent yet. Update the app to open it.",
    reading: "",
    choices: &[],
    signs_out: false,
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
        "finishes-update" => Some(&SENDING),
        "waits-to-send" => Some(&PAUSED),
        "fetches-to-read" => Some(&FETCHING),
        "earlier-release" => Some(&EARLIER_RELEASE),
        "update-needed" => Some(&OUTDATED),
        _ => None,
    }
}

/// The same for a stream of the profile, whose content is the account's.
pub fn of_account(control: &str) -> Option<&'static Waits> {
    match control {
        "waits-for-connection" => Some(&ACCOUNT_NO_SERVER),
        "waits-for-access" => Some(&ACCOUNT_NO_ACCESS),
        control => of(control),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The hub is no space, so what is said there names none, and it offers
    /// the same.
    #[dialog_common::test]
    fn it_names_the_account_where_the_profile_waits() {
        for control in ["waits-for-connection", "waits-for-access"] {
            let (space, account) = (of(control).unwrap(), of_account(control).unwrap());
            assert!(space.title.contains("his space"));
            assert!(!account.title.contains("space") && !account.message.contains("This space"));
            assert_eq!(account.choices.len(), space.choices.len());
            assert!(account.signs_out && account.message.contains("ign out"));
            assert!(!space.signs_out, "a space's page signs nobody out");
        }
        let held = of_account("earlier-release").unwrap();
        assert_eq!(held.title, EARLIER_RELEASE.title);
        assert!(of_account("pending").is_none());
    }
}
