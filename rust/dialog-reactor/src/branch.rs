//! Branch-scoped chain handles plus the cached state and the
//! handle returned by [`BranchReference::acquire`].

mod reference;
mod session;
mod state;

pub use reference::{BranchReference, ProfileUpgrade, migrate};
pub use session::BranchSession;
pub(crate) use state::is_own;
pub use state::{BranchState, DeliveryHold, Step, Waiting};
