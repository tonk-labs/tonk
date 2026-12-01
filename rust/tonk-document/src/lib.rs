//! Automerge documents in tonk.
//!
//! An Automerge document has a stable entity. Each branch claims its current
//! heads and carries the change records needed to reconstruct their history.
//! A replica caches document bytes in a local memory cell shared by its
//! branches. Readers select the changes reachable from the requested branch.
//! Older spaces can pull their original document cell before their first
//! write publishes change records with the branch.
//!
//! Everything here is host-neutral. The service worker and the native
//! CLI call the same functions and differ only in when they call them.

pub mod cell;
pub mod command;
pub mod engine;
pub mod formula;
pub mod session;
pub mod sync;
pub mod transfer;

pub use cell::{CellError, LocalCell, RemoteCell, Transport};
pub use engine::{
    ChangeInfo, Content, DiffOp, Document, DocumentError, Edit, Format, Sheet, Stamp, Table,
};
pub use session::{DocumentEnv, SessionError, Snapshot, Written};
pub use sync::{Marker, Outcome, sync_pass};
