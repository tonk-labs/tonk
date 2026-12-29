//! Transport-agnostic language server for Dialog notation.
//!
//! This crate sits between `dialog-notation`, whose checker says what
//! is wrong in a document, and whatever runtime hosts the server (the
//! in-browser service worker). It owns:
//!
//! - **JSON-RPC dispatch.** Incoming messages are parsed, routed to a
//!   typed handler, and the handler's reply (if any) is serialized
//!   back. Hosts pump bytes; this crate does the routing.
//! - **Document state.** Per-`Uri` text buffers, populated by
//!   `textDocument/didOpen` and updated by `textDocument/didChange`.
//!   The state is the *source of truth* the server validates against;
//!   clients don't re-send the document on every diagnostic poll.
//! - **Capability negotiation.** A static set of advertised
//!   capabilities returned from `initialize`.
//! - **A push channel.** `Server::take_outbound` drains any
//!   server-initiated notifications (most importantly
//!   `textDocument/publishDiagnostics`) the host should forward to the
//!   client. Hosts decide *how* to forward; this crate just queues.
//!
//! The crate has no `tokio` and no I/O of its own: it reads a branch
//! through what the host hands it ([`EnvProvider`]).

mod cursor;
mod document;
mod env;
mod jsonrpc;
mod names;
mod server;
#[cfg(test)]
mod tests;
mod words;

pub use document::{checked_diagnostics, range};
pub use env::{EnvProvider, NoEnv, NoOpened, NoQueryEnv, Opened, Repo};
pub use server::Server;
