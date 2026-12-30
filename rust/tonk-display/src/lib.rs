//! `<tonk-display>`: a custom element that shows a view of an entity, or of a
//! whole concept, drawn by the worker from what a branch declares.
//!
//! See `element` for what it asks and how it stands, and `drawing` for
//! how what the worker says is put on the page.

#![warn(missing_docs)]

/// What a display resolved, as notation: every screen here that shows some
/// takes it from this.
#[cfg(any(target_arch = "wasm32", test))]
mod notation_format;
#[cfg(any(target_arch = "wasm32", test))]
mod notation_tokens;

#[cfg(any(target_arch = "wasm32", test))]
mod blob_url;
/// What the worker draws, as it stands on the page.
#[cfg(target_arch = "wasm32")]
mod drawing;
#[cfg(target_arch = "wasm32")]
mod element;
#[cfg(target_arch = "wasm32")]
mod saving;
// The generated-JS half of the author-element runtime. Pure
// string assembly over folded facts, so its tests run natively;
// the DOM half lives in `assets/element-runtime.js` and is
// exercised by `tests/element-runtime.mjs` in a real browser.
pub mod element_source;
// The half that ANSWERS `tonk-element-needed`: one document-level
// listener resolving a tag to its definition. Separate from the
// announcing half (`assets/element-runtime.js`) on purpose — neither
// knows how the other works.
#[cfg(target_arch = "wasm32")]
mod element_query;
#[cfg(target_arch = "wasm32")]
mod fallback;
/// The `<tonk-introspect>` overlay: run `inspect` from the command
/// palette, pick a `<tonk-display>`, and see the slots its template
/// filled, which concept fed them, and which of them just changed. The state machine and the slot
/// description types are target-independent so they test natively;
/// the overlay element itself is wasm-only.
#[cfg(any(target_arch = "wasm32", test))]
pub mod introspect;
#[cfg(target_arch = "wasm32")]
mod notation;
#[cfg(target_arch = "wasm32")]
pub mod registry;
#[cfg(target_arch = "wasm32")]
mod upload;
// `state::State` and its `as_str` mapping are target-independent
// — DOM-touching helpers in this module are individually gated
// to wasm32 so native test builds can still exercise the enum.
#[cfg(any(target_arch = "wasm32", test))]
mod state;

/// Register every custom element this crate ships: `<tonk-display>`,
/// `<tonk-notation>`, which shows notation in colour, `<tonk-fallback>`,
/// `<tonk-upload>` and the overlay of "inspect this page".
/// Idempotent.
#[cfg(target_arch = "wasm32")]
pub fn register() {
    // Expose this realm's counters as `globalThis.__tonkDiagnostics`.
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    tonk_common::diagnostics::install_global();
    // Installed first: a tag announced while the other elements are
    // still registering is queued as a DOM mutation, not lost, but the
    // listener has to exist before the first sweep.
    registry::install();
    introspect::register();
    notation::register();
    element::register();
    fallback::register();
    upload::register();
}
