//! The environment seam — the port the language server defines
//! and the host implements.
//!
//! The language server resolves diagnostics, completion, and
//! hover against the *live environment* the document belongs to.
//! It must not know how that environment is opened — that is the
//! host's job (a reactor session in the worker, nothing at all in
//! a standalone editor). So the language server defines the port;
//! the host implements it; the dependency points host → language
//! server.
//!
//! Per-request, the language server hands the host an
//! [`EnvProvider`] and asks it to [`open`](EnvProvider::open)
//! the document's branch and what it is read through. The
//! returned [`Opened`] keeps both borrowable for the request's
//! lifetime: dialog's checker takes `opened.branch()` and
//! `opened.env()`.

use async_trait::async_trait;
use dialog_capability::{Command, Provider};
use dialog_notation::live::Reader;
use dialog_repository::Branch;

/// Which repository a document's branch lives in.
///
/// The profile is not a repository you can name: it lives in its
/// own namespace, reached through a distinct handle on the host
/// (`profile_repository()` rather than `repository(name)`). A
/// bare string can't express that, so the seam carries the
/// distinction as a type instead — otherwise a profile document
/// resolves to a *named* repo that does not exist, the host
/// returns `None`, and completion silently degrades to built-ins.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Repo {
    /// The profile-as-repository, with the profile's name. The
    /// name is carried for forward compatibility; the profile
    /// endpoint is singular today.
    Profile(String),
    /// A named repository (a `did:key` or plain name).
    Named(String),
}

/// The port the host implements so the language server can open
/// the live branch of a document.
///
/// The language server parses a document URI to a [`Repo`] plus a
/// branch and calls [`open`](Self::open) per request. Returning
/// `None` is fine: the language server then sees only the
/// document's own declarations.
///
/// `?Send` on wasm because the host's opened value often borrows
/// a non-`Send` reactor session.
#[cfg_attr(not(target_arch = "wasm32"), async_trait)]
#[cfg_attr(target_arch = "wasm32", async_trait(?Send))]
pub trait EnvProvider {
    /// What [`open`](Self::open) hands back when the host knows
    /// the branch — a branch and its env, which the LSP borrows
    /// from for the request's lifetime.
    type Opened: Opened;

    /// Open the live branch of `(repo, branch)`,
    /// or `None` when the host knows no such branch.
    async fn open(&self, repo: &Repo, branch: &str) -> Option<Self::Opened>;
}

/// A live branch and what it is read through, held just long
/// enough for one LSP request.
pub trait Opened {
    /// What the branch is read through.
    type Env: Reader;

    /// The branch the document is for.
    fn branch(&self) -> &Branch;

    /// What the branch is read through.
    fn env(&self) -> &Self::Env;
}

/// An [`EnvProvider`] with no host behind it —
/// [`open`](Self::open) always returns `None`. Tests and a
/// standalone editor pass this so the language server resolves
/// only the document's own declarations.
pub struct NoEnv;

/// The never-constructed [`Opened`] value [`NoEnv`] would return.
///
/// `NoEnv::open` is hardwired to `None`, so no value of this type
/// is ever produced; the [`Opened`] impl exists only to satisfy
/// the associated-type bound. Every method is unreachable —
/// `match *self {}` discharges the uninhabited type.
pub enum NoOpened {}

/// The never-constructed env [`NoOpened`] would carry.
///
/// Uninhabited: a [`Reader`] by a blanket [`Provider`] impl over
/// any [`Command`] and an empty [`Holds`](dialog_common::Holds).
pub enum NoQueryEnv {}

// `Provider` is async-trait-generated; on native it boxes the
// future as `Pin<Box<dyn Future + Send>>`, which requires the
// captured `C::Input` to be `Send`. The bound is unreachable —
// `NoQueryEnv` is uninhabited so `execute` is never called — but
// the trait dispatch still inspects it. On wasm the trait is
// `?Send`, so the bound is unneeded.
#[cfg(not(target_arch = "wasm32"))]
#[dialog_capability::provider]
impl<C: Command> Provider<C> for NoQueryEnv
where
    C::Input: Send + 'static,
{
    async fn execute(&self, _input: C::Input) -> C::Output {
        match *self {}
    }
}

#[cfg(target_arch = "wasm32")]
#[dialog_capability::provider]
impl<C: Command> Provider<C> for NoQueryEnv
where
    C::Input: 'static,
{
    async fn execute(&self, _input: C::Input) -> C::Output {
        match *self {}
    }
}

// Holds nothing, as an uninhabited environment can hold nothing.
impl dialog_common::Holds for NoQueryEnv {
    fn held(&self, _key: &str) -> Option<dialog_common::Held> {
        match *self {}
    }

    fn hold(&self, _key: String, _handle: dialog_common::Held) {
        match *self {}
    }
}

impl Opened for NoOpened {
    type Env = NoQueryEnv;

    fn branch(&self) -> &Branch {
        match *self {}
    }

    fn env(&self) -> &Self::Env {
        match *self {}
    }
}

#[cfg_attr(not(target_arch = "wasm32"), async_trait)]
#[cfg_attr(target_arch = "wasm32", async_trait(?Send))]
impl EnvProvider for NoEnv {
    type Opened = NoOpened;

    async fn open(&self, _repo: &Repo, _branch: &str) -> Option<Self::Opened> {
        None
    }
}
