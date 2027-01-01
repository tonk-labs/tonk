//! URL builders for the worker's HTTP endpoints.
//!
//! Each operation has its endpoint:
//!
//! | Op       | Path                                                |
//! |----------|-----------------------------------------------------|
//! | query    | `/api/repository/{space}/branch/{branch}/query`     |
//! | subscribe| `/api/repository/{space}/branch/{branch}/query?level=N` |
//! | draw     | `/api/repository/{space}/branch/{branch}/view?level=N` |
//! | fire     | `/api/repository/{space}/branch/{branch}/view/fired` |
//! | move     | `/api/repository/{space}/branch/{branch}/move/{choice}` |
//! | claim    | `/api/repository/{space}/branch/{branch}/transact`  |
//! | evaluate | `/api/repository/{space}/branch/{branch}/evaluate`  |
//!
//! When neither `space` nor `branch` annotation is present, the
//! builders fall back to the bare endpoint path. This path is
//! only valid inside the iframe bridge where the SW intercepts.
//! In top-level pages, the host should always have annotated
//! context — missing context will produce a 405.
//!
//! A `profile` annotation (from `<tonk-repository profile>`) targets
//! the profile's own repository. It is a repository like any other,
//! reached through the same routes under the `profile:tonk` alias the
//! worker resolves to the profile's key; the `space` name is irrelevant
//! in profile mode.
//!
//! A branch with no space is not a route: outside profile mode the
//! repository segment is required, and there is no default space to
//! fill it with. `ops::route_from` rejects that pairing before it
//! reaches these builders, so `space = None` here means the bare
//! endpoint.

use crate::Move;

/// What a stream carries, and so which route opens it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Carries {
    /// The rows of a query.
    Rows,
    /// What draws a view, as the operations of `dialog_html::wire`.
    Drawing,
}

const DEFAULT_BRANCH: &str = "main";

/// Build the `/query` URL — used by `tonk-query`. A subscription
/// has the same endpoint, distinguished by the `accept` header.
pub(crate) fn query_url(space: Option<&str>, branch: Option<&str>, profile: bool) -> String {
    endpoint(space, branch, profile, "query")
}

/// Build the URL a stream is opened at. `level` is the
/// consumer's nesting depth; the worker notifies lower levels first, so
/// outer displays hear of a change before the displays nested in them.
pub(crate) fn subscribe_url(
    carries: Carries,
    space: Option<&str>,
    branch: Option<&str>,
    profile: bool,
    level: u32,
) -> String {
    let route = match carries {
        Carries::Rows => "query",
        Carries::Drawing => "view",
    };
    let url = endpoint(space, branch, profile, route);
    format!("{url}?level={level}")
}

/// Build the URL an event of a drawn view is sent to.
pub(crate) fn fired_url(space: Option<&str>, branch: Option<&str>, profile: bool) -> String {
    endpoint(space, branch, profile, "view/fired")
}

/// Build the URL that has a branch moved as `choice` says.
pub(crate) fn move_url(
    space: Option<&str>,
    branch: Option<&str>,
    profile: bool,
    choice: Move,
) -> String {
    let choice = match choice {
        Move::Convert => "move/convert",
        Move::Send => "move/send",
        Move::Read => "move/read",
    };
    endpoint(space, branch, profile, choice)
}

/// Build the `/transact` URL for `tonk-claim`.
pub(crate) fn transact_url(space: Option<&str>, branch: Option<&str>, profile: bool) -> String {
    endpoint(space, branch, profile, "transact")
}

/// Build the `/evaluate` URL for `tonk-evaluate`. When `transact`
/// is `false` the `?transact=false` query is appended so the
/// worker runs queries + planning but drops the commit — the
/// dry-run an editor uses to preview a half-typed buffer.
pub(crate) fn evaluate_url(
    space: Option<&str>,
    branch: Option<&str>,
    profile: bool,
    transact: bool,
) -> String {
    let url = endpoint(space, branch, profile, "evaluate");
    if transact {
        url
    } else {
        format!("{url}?transact=false")
    }
}

fn endpoint(space: Option<&str>, branch: Option<&str>, profile: bool, route: &str) -> String {
    if profile {
        return format!(
            "/api/repository/profile:tonk/branch/{}/{route}",
            branch.unwrap_or(DEFAULT_BRANCH),
        );
    }
    match space {
        Some(space) => format!(
            "/api/repository/{space}/branch/{}/{route}",
            branch.unwrap_or(DEFAULT_BRANCH),
        ),
        None => format!("/{route}"),
    }
}
